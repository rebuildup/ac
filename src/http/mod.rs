//! Synchronous `AtCoder` HTTP client (`ureq`, no async runtime).
//!
//! Owns the cookie jar (`REVEL_SESSION` rotation is persisted back to
//! `.atc/credentials/`), classifies login redirects and Cloudflare
//! challenge pages, and exposes the small request surface the
//! commands need. Cookie values never appear in errors or logs.
//!
//! Submodules: [`classify`] (challenge/login classification),
//! [`jar`] (cookie jar + credential normalization), and
//! [`resolver`] (deadline-bounded DNS).

pub mod classify;
pub mod jar;
pub(crate) mod resolver;
mod transport;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::error::{AppError, Result};
use crate::state::{CredentialBase, WorkspaceRoot};

use classify::classify_liveness;
use jar::{CookieJar, normalize_cookie};

/// `AtCoder` origin; all endpoints are relative to this.
pub const ATCODER_BASE: &str = "https://atcoder.jp";

/// `User-Agent` sent on every request.
pub const USER_AGENT: &str = concat!("atc/", env!("CARGO_PKG_VERSION"));

/// Session cookie name managed by the jar.
pub(crate) const SESSION_COOKIE: &str = "REVEL_SESSION";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// One HTTP response with headers kept as lowercase name/value pairs.
#[derive(Debug)]
pub struct Response {
    /// HTTP status code.
    pub status: u16,
    /// Effective URL (after redirects when followed).
    pub url: String,
    /// Response headers, names lowercased, in received order.
    pub headers: Vec<(String, String)>,
    /// Raw body bytes.
    pub body: Vec<u8>,
}

impl Response {
    /// First header value matching `name` (case-insensitive input).
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// All `Set-Cookie` values, in order.
    pub fn set_cookies(&self) -> impl Iterator<Item = &str> {
        self.headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, value)| value.as_str())
    }

    /// `Location` header value.
    #[must_use]
    pub fn location(&self) -> Option<&str> {
        self.header("location")
    }

    /// Body as UTF-8 text (lossy).
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Observed authentication state from `GET /settings`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthState {
    /// No successful check yet.
    Unknown,
    /// Redirected to `/login` (or no session cookie).
    Anonymous,
    /// `/settings` returned 200.
    Authenticated,
}

/// The `AtCoder` client: transport + cookie jar + credential persistence.
pub struct Client {
    follow: ureq::Agent,
    no_follow: ureq::Agent,
    jar: Mutex<CookieJar>,
    project: WorkspaceRoot,
    /// Credential state this client last observed or committed;
    /// import commits and the anonymous-cookie gate compare against
    /// it. Updated when `import_session` commits so repeated imports
    /// on one client stay consistent.
    base: Mutex<CredentialBase>,
    /// Login generation this client is bound to: the generation
    /// loaded at construction, or the one `import_session` committed.
    /// Rotation writes are generation- and cookie-checked against it
    /// so a stale client cannot overwrite a newer login, a logout,
    /// or a newer cookie inside the same generation.
    generation: Mutex<Option<String>>,
    /// `true` while `import_session` verifies a candidate: store
    /// writes are suppressed so an unverified cookie can never
    /// reach `session.json` before the explicit commit.
    verifying: AtomicBool,
    /// URL polled by `check_session` (`{ATCODER_BASE}/settings`).
    settings_url: String,
    authed: Mutex<AuthState>,
}

impl Client {
    /// Builds a client for `project`, loading any stored session.
    pub fn new(project: WorkspaceRoot) -> Self {
        Self::with_settings_url(project, format!("{ATCODER_BASE}/settings"))
    }

    fn with_settings_url(project: WorkspaceRoot, settings_url: String) -> Self {
        let build = |redirects: u32| {
            ureq::AgentBuilder::new()
                .redirects(redirects)
                .timeout(REQUEST_TIMEOUT)
                // `.timeout()` only bounds connect + headers; socket
                // reads/writes during the body phase use these.
                // Without them a stalled or trickling body blocks
                // `read_to_end` forever.
                .timeout_read(REQUEST_TIMEOUT)
                .timeout_write(REQUEST_TIMEOUT)
                .resolver(resolver::TimeoutResolver)
                .user_agent(USER_AGENT)
                .build()
        };
        let follow = build(10);
        let no_follow = build(0);
        let stored = crate::state::load_session_info(&project);
        let mut jar = CookieJar::default();
        if let Some(info) = &stored {
            jar.insert(SESSION_COOKIE, &info.cookie);
        }
        let generation = stored.as_ref().and_then(|info| info.generation.clone());
        let base = CredentialBase {
            had_session: stored.is_some(),
            generation: generation.clone(),
        };
        Self {
            follow,
            no_follow,
            jar: Mutex::new(jar),
            base: Mutex::new(base),
            generation: Mutex::new(generation),
            verifying: AtomicBool::new(false),
            settings_url,
            authed: Mutex::new(AuthState::Unknown),
            project,
        }
    }

    /// The project this client writes credentials into.
    #[must_use]
    pub fn project(&self) -> &WorkspaceRoot {
        &self.project
    }

    /// Last observed auth state.
    #[must_use]
    pub fn auth_state(&self) -> AuthState {
        *self
            .authed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `GET` following redirects.
    ///
    /// # Errors
    ///
    /// Transport failure or environment error.
    pub fn get(&self, url: &str) -> Result<Response> {
        self.request("GET", url, &[], None, true)
    }

    /// `GET` without following redirects (observes raw 3xx).
    ///
    /// # Errors
    ///
    /// Same as [`Client::get`].
    pub fn get_no_redirect(&self, url: &str) -> Result<Response> {
        self.request("GET", url, &[], None, false)
    }

    /// `POST` with an `application/x-www-form-urlencoded` body,
    /// without following redirects.
    ///
    /// # Errors
    ///
    /// Same as [`Client::get`].
    pub fn post_form(&self, url: &str, fields: &[(String, String)]) -> Result<Response> {
        let body = fields
            .iter()
            .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        self.request(
            "POST",
            url,
            &[(
                "content-type".to_owned(),
                "application/x-www-form-urlencoded".to_owned(),
            )],
            Some(body.into_bytes()),
            false,
        )
    }

    /// Liveness check: `GET /settings` without redirects. Returns the
    /// observed state and the response body (for account extraction).
    ///
    /// # Errors
    ///
    /// Transport/HTTP errors, challenge pages.
    pub fn check_session(&self) -> Result<(AuthState, Response)> {
        // The cookie about to be sent doubles as the rotation
        // compare token for the post-check persist inside `request`
        // and the one below (needed once `authed` is updated).
        let sent = {
            let jar = self
                .jar
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            jar.session().map(str::to_owned)
        };
        let response = self.get_no_redirect(&self.settings_url)?;
        let state = classify_liveness(&response)?;
        *self
            .authed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = state;
        self.persist_if_rotated(sent.as_deref());
        Ok((state, response))
    }

    /// Ensures an authenticated session, checking the server only
    /// when the workspace has a saved credential.
    ///
    /// # Errors
    ///
    /// [`AppError::usage`] when not authenticated.
    pub fn ensure_authenticated(&self) -> Result<()> {
        if self.auth_state() == AuthState::Authenticated {
            return Ok(());
        }
        let had_session = self
            .base
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .had_session;
        if had_session && self.check_session()?.0 == AuthState::Authenticated {
            return Ok(());
        }
        Err(AppError::usage(
            "not logged in to AtCoder; run `atc login` first",
        ))
    }

    /// Verifies a `REVEL_SESSION` candidate against `/settings` and,
    /// on success, commits it as the project credential, returning
    /// the new login generation (`None` when nothing was stored) for
    /// conditional follow-up writes.
    ///
    /// The candidate never touches `session.json` before the commit:
    /// store writes are suppressed while `verifying` is set, so a
    /// rejected candidate cannot clobber the current credential
    /// mid-check. The commit itself is conditional on the credential
    /// state this client last observed — an intervening `atc login`,
    /// `atc logout`, or credential expiry fails it instead of
    /// resurrecting stale state.
    ///
    /// # Errors
    ///
    /// [`AppError::usage`] when the candidate is rejected or the
    /// credential store moved on during verification.
    pub fn import_session(&self, cookie: &str) -> Result<Option<String>> {
        let value = normalize_cookie(cookie)
            .ok_or_else(|| AppError::usage("empty or malformed session cookie value"))?;
        let previous = {
            let mut jar = self
                .jar
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let previous = jar.session().map(str::to_owned);
            jar.insert(SESSION_COOKIE, &value);
            previous
        };
        self.verifying.store(true, Ordering::SeqCst);
        let checked = self.check_session();
        self.verifying.store(false, Ordering::SeqCst);
        let commit = match checked {
            Ok((AuthState::Authenticated, _)) => {
                let session = {
                    let jar = self
                        .jar
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    jar.session().map(str::to_owned)
                };
                session.map(|session| {
                    let base = self
                        .base
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    crate::state::save_new_session(self.project(), &session, &base)
                })
            }
            _ => None,
        };
        match commit {
            // `Some(Ok(Some(gen)))`: verified and committed.
            Some(Ok(Some(generation))) => {
                *self
                    .generation
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(generation.clone());
                *self
                    .base
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = CredentialBase {
                    had_session: true,
                    generation: Some(generation.clone()),
                };
                Ok(Some(generation))
            }
            // Verified but the store moved on mid-check: stale
            // import, restore and ask for a retry.
            Some(Ok(None)) => {
                self.restore_session(previous.as_deref());
                Err(AppError::usage(
                    "credential changed while logging in; run `atc login` again",
                ))
            }
            // Verified with no cookie in the jar (cannot happen for
            // an authenticated /settings, but stay total).
            Some(Err(err)) => {
                self.restore_session(previous.as_deref());
                Err(err)
            }
            // Rejected or unverifiable candidate.
            None => {
                self.restore_session(previous.as_deref());
                match checked {
                    Ok(_) => Err(AppError::usage("AtCoder rejected the session")),
                    Err(err) => Err(err),
                }
            }
        }
    }

    /// Deletes the in-memory jar and the stored credential.
    ///
    /// # Errors
    ///
    /// Store deletion failures.
    pub fn logout(&self) -> Result<()> {
        {
            let mut jar = self
                .jar
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *jar = CookieJar::default();
        }
        *self
            .authed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = AuthState::Anonymous;
        crate::state::clear_session(self.project())
    }
}

/// Bounded plain-text `GET` for public endpoints outside [`Client`]
/// (cache fetches, `atc doctor`'s reachability probe): the shared DNS
/// pool, per-operation timeouts, and a total body deadline — the
/// same guarantees client requests get, without cookies or retries.
///
/// # Errors
///
/// Transport failures, non-200 statuses, or body-deadline expiry.
pub(crate) fn fetch_text(url: &str, cap: Duration) -> Result<String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(cap)
        .timeout_read(cap)
        .timeout_write(cap)
        .resolver(resolver::TimeoutResolver)
        .user_agent(USER_AGENT)
        .build();
    let response = agent
        .get(url)
        .call()
        .map_err(|e| AppError::env(format!("GET {url} failed: {e}")))?;
    if response.status() != 200 {
        return Err(AppError::env(format!(
            "GET {url} returned http {}",
            response.status()
        )));
    }
    let body = read_body(url, response.into_reader(), cap)?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Reads a response body to EOF under a total deadline. Each socket
/// read is already bounded by `timeout_read`; this bounds the whole
/// body phase so a trickling response cannot stretch it forever.
pub(crate) fn read_body(
    url: &str,
    mut reader: impl std::io::Read,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let deadline = std::time::Instant::now() + timeout;
    let mut body = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => return Ok(body),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(e) => {
                return Err(AppError::env(format!(
                    "cannot read response from {url}: {e}"
                )));
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err(AppError::env(format!(
                "response body from {url} exceeded {timeout:?}"
            )));
        }
    }
}

/// Percent-encodes one form field component (RFC 3986 unreserved set).
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for &b in value.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests;
