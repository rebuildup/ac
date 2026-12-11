//! Submission pipeline: fixed byte strings, provenance, state machine, and
//! reconciliation with official history (C-07).
//!
//! Owned by issue #21. The pipeline persists an intent before any network
//! send, fixes the exact source bytes, resolves the live `data.LanguageId`
//! option, sends through the [`gateway::SubmissionGateway`] seam, tracks
//! official results, and reconciles `unknown` outcomes against official
//! history. It never resends automatically; a resend is a new explicit
//! intent.

mod gateway;
mod language;
mod pipeline;
mod reconcile;
mod source;
mod state;

pub use gateway::{
    GatewayError, LanguageOption, OfficialSubmissionRow, PostOutcome, StatusEntry,
    SubmissionGateway, SubmissionPost, SubmissionStatusSnapshot, SubmitForm, TurnstileTokenSource,
};
pub use language::{LanguageError, ResolvedLanguage};
pub use pipeline::{
    MATCH_WINDOW_MS, MAX_HISTORY_PAGES, NOT_ACCEPTED_AFTER_MS, ReconcileConfig, ReconcileOutcome,
    SendOutcome, SubmissionPipeline, SubmissionPlan, SubmitError,
};
pub use reconcile::{MatchConfidence, MatchDecision, SourceEvidence, StatusClass};
pub use source::{PreparedSubmission, SourcePreview, SubmissionTarget};
pub use state::SubmissionState;
