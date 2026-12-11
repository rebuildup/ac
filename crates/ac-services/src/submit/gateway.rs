//! Network seam for the submission pipeline.
//!
//! `ac-services` owns the state machine and persistence contract; the
//! concrete `AtCoder` transport lives in `ac-network`, which implements
//! [`SubmissionGateway`] for its session client. Keeping the trait here
//! preserves the dependency direction in `architecture.md` §7: services do
//! not depend on the network crate.

use serde_json::Value;

/// One selectable language on the official submit form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanguageOption {
    /// Value submitted as `data.LanguageId`.
    pub id: String,
    /// Display name shown to the user (matched against the requested
    /// language pattern).
    pub name: String,
}

/// Parsed submit form metadata needed to POST a submission.
///
/// The CSRF token is session-bound and is deliberately not persisted by the
/// pipeline; `send` fetches a fresh form before every POST attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmitForm {
    /// Hidden `csrf_token` field value.
    pub csrf_token: String,
    /// Language options for the requested problem.
    pub languages: Vec<LanguageOption>,
    /// Task screen names the form advertises, when exposed as options.
    pub tasks: Vec<String>,
    /// Cloudflare Turnstile sitekey when the form embeds a challenge
    /// widget (`cf-turnstile-response` must accompany the POST, issue
    /// #494). `None` when `AtCoder` does not challenge this submit.
    pub turnstile_sitekey: Option<String>,
}

/// One row from the official `submissions/me` history table.
///
/// Fields stay raw strings because the official markup is the contract;
/// reconciliation parsing lives in [`crate::submit::reconcile`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfficialSubmissionRow {
    /// Official submission id parsed from the detail link.
    pub submission_id: String,
    /// Display timestamp as rendered by `AtCoder`.
    pub submitted_at: String,
    /// Task screen name, when the cell carries a task link.
    pub task: Option<String>,
    /// Language display name as rendered.
    pub language: String,
    /// Code size cell text (for example `1234 Byte`).
    pub code_size: Option<String>,
    /// Judge status text.
    pub status: String,
}

/// One entry in the official `status/json` response.
#[derive(Clone, Debug)]
pub struct StatusEntry {
    /// Official submission id this status describes.
    pub submission_id: String,
    /// Raw `html` fragment (verdict or `N/M` progress payload).
    pub html: Value,
    /// Optional score reported by the status endpoint.
    pub score: Option<f64>,
}

/// Snapshot of the official `status/json` endpoint.
#[derive(Clone, Debug, Default)]
pub struct SubmissionStatusSnapshot {
    /// Server-suggested polling interval in milliseconds, when present.
    pub interval_ms: Option<u64>,
    /// Status entries keyed by submission id.
    pub entries: Vec<StatusEntry>,
}

/// Exact form payload for `POST /contests/{contest}/submit`.
#[derive(Clone, Debug)]
pub struct SubmissionPost {
    /// Contest slug used in the URL path.
    pub contest: String,
    /// Task screen name posted as `data.TaskScreenName`.
    pub problem: String,
    /// Resolved `data.LanguageId`.
    pub language_id: String,
    /// Fresh `csrf_token` for this attempt.
    pub csrf_token: String,
    /// Exact source bytes posted as `sourceCode`.
    pub source: Vec<u8>,
    /// Fresh Cloudflare Turnstile token posted as
    /// `cf-turnstile-response`; required when the submit form carries a
    /// challenge widget (issue #494). Tokens are single-use, so the
    /// pipeline obtains one per POST attempt.
    pub turnstile_token: Option<String>,
}

/// Classification of a completed POST attempt.
///
/// `Unknown` is deliberately distinct from `Rejected`: it means the request
/// may have reached the server, so the pipeline must reconcile against
/// official history instead of resending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostOutcome {
    /// Official site acknowledged the submission (redirect to
    /// `submissions/me`).
    Accepted {
        /// Redirect target reported by the site, when present.
        location: Option<String>,
    },
    /// The site or transport proved the submission was not accepted.
    Rejected {
        /// Human-readable reason for diagnostics.
        reason: String,
    },
    /// The request may have been accepted but the outcome is ambiguous.
    Unknown {
        /// Human-readable reason for diagnostics.
        reason: String,
    },
    /// The request never left the client (DNS/connect refusal), so a single
    /// automatic retry is allowed by the pipeline.
    NotSent {
        /// Human-readable reason for diagnostics.
        reason: String,
    },
}

/// Errors that prevent a gateway read/write from producing a usable result.
///
/// POST transport ambiguity is reported through [`PostOutcome`], not this
/// error type; `GatewayError` is for failures where no HTTP outcome can be
/// interpreted (for example an unparsable page or a local request build
/// failure).
#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    /// The gateway is unavailable or returned an unusable response.
    #[error("submission gateway unavailable: {0}")]
    Unavailable(String),
    /// The session is not authenticated for the requested operation.
    #[error("authentication required: {0}")]
    AuthRequired(String),
    /// Official markup no longer matches the parser contract.
    #[error("official response parse failed: {0}")]
    Parse(String),
    /// The response was structurally invalid for the requested operation.
    #[error("invalid official response: {0}")]
    InvalidResponse(String),
}

/// Browser-side source of Cloudflare Turnstile tokens (issue #494).
///
/// Turnstile tokens can only be minted inside a real browser on
/// `atcoder.jp`; the daemon reaches the paired `ac` extension through its
/// loopback bridge. `paired` reports whether an extension poller was
/// seen recently so callers can distinguish "challenge required, pair
/// the extension" from "extension unreachable".
pub trait TurnstileTokenSource: Send + Sync {
    /// Returns a fresh single-use token for `sitekey`, or an error
    /// describing why the browser challenge could not be completed.
    ///
    /// # Errors
    ///
    /// Returns a human-readable reason when no paired extension is
    /// reachable, the mint times out, or the extension reports failure.
    fn turnstile_token(&self, sitekey: &str) -> Result<String, String>;

    /// `true` when an extension poller contacted the bridge recently.
    fn paired(&self) -> bool;
}

/// Official-history boundary used by the submission pipeline.
///
/// Implementations must be synchronous and blocking; the `ac-network`
/// adapter wraps the shared `Client` so rate limiting, cookie handling, and
/// auth checks stay in one place. `Send + Sync` lets the daemon share one
/// gateway across IPC worker threads.
pub trait SubmissionGateway: Send + Sync {
    /// Fetches the submit form (or problem page fallback) for `problem`.
    ///
    /// # Errors
    ///
    /// Returns [`GatewayError`] when the form cannot be fetched or parsed.
    fn submit_form(&self, contest: &str, problem: &str) -> Result<SubmitForm, GatewayError>;

    /// Fetches one page of the authenticated user's submission history.
    ///
    /// # Errors
    ///
    /// Returns [`GatewayError`] when the page cannot be fetched or parsed.
    fn my_submissions(
        &self,
        contest: &str,
        page: u32,
    ) -> Result<Vec<OfficialSubmissionRow>, GatewayError>;

    /// Fetches judge status for the given official submission ids.
    ///
    /// # Errors
    ///
    /// Returns [`GatewayError`] when the status endpoint cannot be read.
    fn submission_status(
        &self,
        contest: &str,
        submission_ids: &[String],
    ) -> Result<SubmissionStatusSnapshot, GatewayError>;

    /// Fetches the exact source bytes shown on a submission detail page.
    ///
    /// # Errors
    ///
    /// Returns [`GatewayError`] when the page cannot be fetched or the
    /// source block cannot be extracted.
    fn submission_source(
        &self,
        contest: &str,
        submission_id: &str,
    ) -> Result<Vec<u8>, GatewayError>;

    /// Sends one POST attempt. Implementations must not retry ambiguous
    /// outcomes; classification is returned as [`PostOutcome`].
    ///
    /// # Errors
    ///
    /// Returns [`GatewayError`] only for local failures that prevent
    /// building or dispatching the request.
    fn post_submission(&self, post: &SubmissionPost) -> Result<PostOutcome, GatewayError>;
}
