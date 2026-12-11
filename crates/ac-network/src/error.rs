//! Error type shared by the whole `ac-network` crate.

use thiserror::Error;

/// Errors surfaced by the `AtCoder` communication layer.
#[derive(Debug, Error)]
pub enum Error {
    /// The HTTP transport failed (DNS, TLS, timeout, connection reset).
    #[error("transport failure: {0}")]
    Transport(#[source] TransportError),
    /// The endpoint returned a non-retryable HTTP error status.
    #[error("http {status} from {url}")]
    HttpStatus {
        /// HTTP status code.
        status: u16,
        /// Request URL.
        url: String,
    },
    /// The endpoint redirected to `/login` or the session liveness check
    /// failed: the stored `REVEL_SESSION` is expired or absent.
    #[error("authentication required: {0}")]
    AuthRequired(AuthRequired),
    /// A response body could not be parsed into the expected shape. Parser
    /// failures are isolated here so official-site markup changes surface
    /// as this error instead of corrupting callers (architecture.md §2).
    #[error("parse failure for {what}: {detail}")]
    Parse {
        /// What was being parsed (e.g. `contest list`).
        what: &'static str,
        /// Human-readable detail; never contains credentials.
        detail: String,
    },
    /// The shared cache or the credential store failed.
    #[error("store failure: {0}")]
    Store(#[from] ac_services::data::Error),
    /// Filesystem failure while reading or writing cache payloads.
    #[error("io failure: {0}")]
    Io(#[from] std::io::Error),
    /// The project-local credential store rejected a load/store operation.
    #[error("credential store failure: {0}")]
    Credentials(String),
    /// All retry attempts were exhausted for a retryable failure.
    #[error("giving up on {url} after {attempts} attempts: {reason}")]
    RetriesExhausted {
        /// Request URL.
        url: String,
        /// Number of attempts performed.
        attempts: u32,
        /// Last failure description; never contains credentials.
        reason: String,
    },
    /// A coalesced (single-flight) request failed; waiters receive this
    /// instead of the leader's concrete error.
    #[error("coalesced request failed: {0}")]
    Coalesced(String),
}

/// Why an authenticated operation cannot proceed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthRequired {
    /// The session cookie is missing or expired (302 → `/login`, or the
    /// `/settings` liveness check returned a redirect).
    SessionExpired,
    /// Turnstile or another interactive challenge blocks programmatic
    /// access; the user must log in via the official browser flow and
    /// re-import `REVEL_SESSION` (spike #7 §「CAPTCHA / 追加認証時の
    /// フォールバック設計」).
    BrowserHandoff,
}

impl std::fmt::Display for AuthRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AuthRequired {
    /// Stable machine-readable name for logs and CLI output.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionExpired => "session-expired",
            Self::BrowserHandoff => "browser-handoff",
        }
    }
}

/// Failures reported by a [`crate::transport::Transport`] implementation.
///
/// Deliberately free of request details: transports must never include
/// headers (and therefore never cookie values) in error text.
#[derive(Debug, Error)]
pub enum TransportError {
    /// The request could not be completed (connect, TLS, protocol).
    #[error("request failed: {0}")]
    Request(String),
    /// The connection could not be established (DNS/connect refusal);
    /// the request provably never reached the server.
    #[error("connect failed: {0}")]
    Connect(String),
    /// The request exceeded its deadline.
    #[error("request timed out")]
    Timeout,
    /// Underlying I/O failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
