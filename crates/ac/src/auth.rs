//! `ac auth`: session login/status/logout (issue #73, spike #7;
//! browser-mediated login per ADR-0018).
//!
//! The daemon owns the live [`ac_network::Client`] behind its contest
//! and submission gateways, so auth commands must mutate that same
//! client through IPC — a CLI-side credential write would leave the
//! daemon's in-memory cookie jar stale until restart. [`AuthGateway`]
//! is the trait-object seam the daemon stores; production implements
//! it on [`crate::contest::ClientGateway`].
//!
//! The session credential is the `REVEL_SESSION` cookie value, kept in
//! the project-local credential store under `.ac/credentials/`
//! (ADR-0019). Cookie
//! values never appear in CLI arguments, results, logs, or errors —
//! only state flags, the `_TS` expiry hint, and the account handle
//! cross this boundary.

use std::io::{IsTerminal, Read};

use ac_network::{AuthState, CredentialStore, Error, Transport};
use serde_json::Value;

use crate::client::CommandError;
use crate::contest::ClientGateway;

/// Re-authentication guidance shared by every auth failure surface
/// (UC-13). Password login is impossible — Cloudflare Turnstile makes
/// the official browser flow the only supported path (spike #7).
pub const REAUTH_GUIDANCE: &str = "run `ac login` and complete the official browser sign-in flow";

/// Result of a live `/settings` liveness check.
#[derive(Clone, Debug)]
pub struct SessionCheck {
    /// Observed auth state.
    pub state: AuthState,
    /// Signed-in account handle parsed from the settings page, when
    /// the markup exposes it (best-effort; `None` is normal).
    pub account: Option<String>,
}

/// Session-auth operations the daemon exposes over IPC.
///
/// Implemented by [`ClientGateway`] so auth commands share the exact
/// client — cookie jar and credential store — used for official
/// fetches. Tests substitute a fake.
pub trait AuthGateway: Send + Sync {
    /// Last known auth state; `Unknown` before the first check.
    fn auth_state(&self) -> AuthState;
    /// `true` when the credential store holds a serialized jar.
    ///
    /// # Errors
    ///
    /// Store read failures.
    fn stored_session(&self) -> Result<bool, Error>;
    /// Credential-store failure recorded while loading the session
    /// jar at client construction or the latest reload (issue #97);
    /// `None` when the last load succeeded.
    fn credential_store_error(&self) -> Option<String>;
    /// `_TS` expiry hint (unix seconds) from the session cookie.
    fn session_expiry(&self) -> Option<i64>;
    /// Live `GET /settings` liveness check plus account extraction.
    ///
    /// # Errors
    ///
    /// Transport, HTTP, auth-challenge, or store errors.
    fn check_session(&self) -> Result<SessionCheck, Error>;
    /// Verify-then-store an imported `REVEL_SESSION` value; rejects
    /// (and restores the previous jar) when liveness fails.
    ///
    /// # Errors
    ///
    /// [`Error::AuthRequired`] when the cookie is rejected; transport
    /// or store errors otherwise.
    fn import_cookie(&self, raw: &str) -> Result<(), Error>;
    /// Clear the in-memory jar and the stored credential.
    ///
    /// # Errors
    ///
    /// Store clear failures.
    fn logout(&self) -> Result<(), Error>;
}

impl<T, C> AuthGateway for ClientGateway<T, C>
where
    T: Transport,
    C: CredentialStore,
{
    fn auth_state(&self) -> AuthState {
        self.client().auth_state()
    }

    fn stored_session(&self) -> Result<bool, Error> {
        self.client().has_stored_credential()
    }

    fn credential_store_error(&self) -> Option<String> {
        self.client().credential_store_error()
    }

    fn session_expiry(&self) -> Option<i64> {
        self.client().session_expiry()
    }

    fn check_session(&self) -> Result<SessionCheck, Error> {
        let (state, body) = self.client().check_session_detail()?;
        let account = (state == AuthState::Authenticated)
            .then(|| String::from_utf8_lossy(&body).into_owned())
            .and_then(|html| ac_network::parsers::settings::account_from_settings(&html));
        Ok(SessionCheck { state, account })
    }

    fn import_cookie(&self, raw: &str) -> Result<(), Error> {
        self.client().import_cookie(raw)
    }

    fn logout(&self) -> Result<(), Error> {
        self.client().logout()
    }
}

/// Verifies a browser-detected cookie candidate through the daemon's
/// `auth.import` contract. `Ok(None)` means `AtCoder` rejected the
/// candidate; transport, daemon, and credential-store failures remain
/// fatal so the browser flow does not hide infrastructure errors.
///
/// # Errors
///
/// Propagates daemon/transport failures and parameter-encoding failure.
pub fn import_cookie_candidate(raw: &str) -> Result<Option<Value>, CommandError> {
    let params = serde_json::to_value(crate::proto::AuthImportParams {
        cookie: raw.to_owned(),
    })
    .map_err(|err| CommandError::failure(format!("cannot encode params: {err}")))?;
    match crate::client::call(crate::proto::AUTH_IMPORT, params) {
        Ok(value) => Ok(Some(value)),
        Err(CommandError::Usage(message)) if message.starts_with("AtCoder session rejected") => {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// Reads the `REVEL_SESSION` value for the hidden `ac auth import`
/// path (ADR-0019: isolated advanced/fixture route, never advertised).
///
/// The value is never accepted as an argument — command lines leak
/// into shell history and the process list. Piped or redirected stdin
/// is read to EOF; a terminal gets an interactive prompt on stderr
/// followed by one input line.
///
/// # Errors
///
/// Returns [`CommandError::Usage`] when stdin yields no value, and
/// [`CommandError::Failure`] on I/O errors.
pub fn read_cookie_input() -> Result<String, CommandError> {
    let mut stdin = std::io::stdin();
    let raw = if stdin.is_terminal() {
        use std::io::Write;
        eprint!("REVEL_SESSION cookie value: ");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        stdin
            .read_line(&mut line)
            .map_err(|err| CommandError::failure(format!("cannot read cookie input: {err}")))?;
        line
    } else {
        let mut buf = String::new();
        stdin
            .read_to_string(&mut buf)
            .map_err(|err| CommandError::failure(format!("cannot read cookie input: {err}")))?;
        buf
    };
    let value = raw.trim();
    if value.is_empty() {
        return Err(CommandError::usage("no cookie value on stdin"));
    }
    Ok(value.to_owned())
}

/// Stable wire name for an [`AuthState`].
#[must_use]
pub fn auth_state_name(state: AuthState) -> &'static str {
    match state {
        AuthState::Unknown => "unknown",
        AuthState::Anonymous => "anonymous",
        AuthState::Authenticated => "authenticated",
    }
}
