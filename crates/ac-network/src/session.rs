//! Session and fetch client: the authenticated `AtCoder` HTTP boundary.
//!
//! [`Client`] owns the cookie jar, the credential-store handle, the rate
//! limiter, and the single-flight coalescer. It implements the auth
//! contract measured in spike #7:
//!
//! - The session credential is the `REVEL_SESSION` cookie, stored in the
//!   OS credential store via [`crate::credentials::CredentialStore`].
//!   Passwords are never handled.
//! - Liveness is `GET /settings`: 200 means authenticated, 302 →
//!   `/login` means expired. Cookie `Expires` is not a lifetime signal.
//! - `Set-Cookie` on every response may rotate the session; rotations are
//!   persisted back to the credential store on a best-effort basis —
//!   a store write failure is recorded via
//!   [`Client::credential_store_error`], never fails the request —
//!   and cookie values are never logged or placed in errors.
//! - Cloudflare Turnstile is detected and surfaced as
//!   [`AuthRequired::BrowserHandoff`]; bypass is never attempted.
//!
//! [`Client::fetch`] layers the shared cache ([`crate::cache`]), the
//! per-kind policy ([`crate::policy`]), rate spacing, exponential
//! backoff, and request coalescing on top of raw sends.

use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use crate::cache::{CachedResponse, ResponseCache, now_unix_millis};
use crate::cookie::{CookieJar, SESSION_COOKIE};
use crate::credentials::CredentialStore;
use crate::error::{AuthRequired, Error, TransportError};
use crate::policy::{DataKind, RatePolicy};
use crate::singleflight::SingleFlight;
use crate::transport::{HttpRequest, HttpResponse, Transport};

/// `AtCoder` origin; all endpoints are relative to this.
pub const ATCODER_BASE: &str = "https://atcoder.jp";

/// `User-Agent` sent on every request (product CLI name is `ac`).
pub const USER_AGENT: &str = concat!("ac/", env!("CARGO_PKG_VERSION"));

/// Result of a [`Client::fetch`] call.
#[derive(Clone, Debug)]
pub struct FetchOutcome {
    /// Response body (fresh or cached).
    pub body: Vec<u8>,
    /// Canonical request URL.
    pub url: String,
    /// Effective URL after redirects (`None` equivalent: same as `url`
    /// for cache hits, which carry no response metadata).
    pub final_url: Option<String>,
    /// HTTP status for live responses; `None` for cache hits.
    pub status: Option<u16>,
    /// Fetch time, unix milliseconds (cache entries carry their original
    /// fetch time — provenance per ADR-0005).
    pub fetched_at: i64,
    /// `true` when the body came from the shared cache.
    pub from_cache: bool,
    /// `true` when a cache hit was served past its TTL (offline/stale
    /// read path).
    pub stale: bool,
}

/// Authentication state known to this client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthState {
    /// No successful check yet this session.
    Unknown,
    /// `/settings` redirected to `/login` (or no session cookie exists).
    Anonymous,
    /// `/settings` returned 200.
    Authenticated,
}

struct SessionState {
    jar: CookieJar,
    auth: AuthState,
    /// Credential-store failure recorded while loading the session
    /// jar or persisting a cookie rotation (issues #97/#167). While
    /// set, the client runs anonymously and rotation writes are
    /// skipped; the error stays visible via
    /// [`Client::credential_store_error`] and is retried on the next
    /// [`Client::check_session`].
    store_error: Option<String>,
}

/// Spacing between request starts; see [`RatePolicy`].
pub struct RateLimiter {
    min_interval: Duration,
    next_allowed: Mutex<Option<SystemTime>>,
}

impl RateLimiter {
    /// Limiter enforcing `min_interval` between request starts.
    #[must_use]
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            next_allowed: Mutex::new(None),
        }
    }

    /// Blocks until the next request may start, then reserves the slot.
    pub fn acquire(&self) {
        if self.min_interval.is_zero() {
            return;
        }
        let wait = {
            let mut next = self
                .next_allowed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = SystemTime::now();
            let start = next.map_or(now, |allowed| allowed.max(now));
            // Reserve the slot before sleeping so concurrent callers
            // queue behind it.
            *next = Some(start + self.min_interval);
            start.duration_since(now).unwrap_or(Duration::ZERO)
        };
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
    }
}

/// The `AtCoder` HTTP client: transport + session + policy + cache seam.
pub struct Client<T, C> {
    transport: T,
    credentials: C,
    state: Mutex<SessionState>,
    rate: RateLimiter,
    policy: RatePolicy,
    flights: SingleFlight<FetchOutcome>,
}

impl<T: Transport, C: CredentialStore> Client<T, C> {
    /// Builds a client, loading any stored session cookie.
    ///
    /// A credential-store read failure does not fail construction
    /// (issue #97): the client starts with an empty jar — anonymous
    /// operation — and records the error for
    /// [`Client::credential_store_error`]. Authenticated operations
    /// still fail closed via [`Client::ensure_authenticated`].
    #[must_use]
    pub fn new(transport: T, credentials: C) -> Self {
        Self::with_policy(transport, credentials, RatePolicy::default())
    }

    /// Builds a client with an explicit rate policy (tests use a zero
    /// interval). See [`Client::new`] for the credential-store
    /// degradation contract.
    #[must_use]
    pub fn with_policy(transport: T, credentials: C, policy: RatePolicy) -> Self {
        let (jar, store_error) = load_session_jar(&credentials);
        Self {
            transport,
            credentials,
            state: Mutex::new(SessionState {
                jar,
                auth: AuthState::Unknown,
                store_error,
            }),
            rate: RateLimiter::new(policy.min_interval),
            policy,
            flights: SingleFlight::default(),
        }
    }

    /// Credential-store failure recorded while loading the session
    /// jar or persisting a cookie rotation, if any (issues #97/#167).
    /// `None` means the last store interaction succeeded — either a
    /// credential is held or the store is simply empty.
    #[must_use]
    pub fn credential_store_error(&self) -> Option<String> {
        lock(&self.state).store_error.clone()
    }

    /// Current authentication state.
    #[must_use]
    pub fn auth_state(&self) -> AuthState {
        lock(&self.state).auth
    }

    /// Imports a pasted `REVEL_SESSION` value (the manual browser-login
    /// flow of spike #7) and verifies it against `GET /settings`.
    ///
    /// Accepts the bare cookie value or a `REVEL_SESSION=<value>` pair.
    /// On verification failure the previous jar is restored.
    ///
    /// # Errors
    ///
    /// Returns [`Error::AuthRequired`] when the cookie is rejected, or
    /// transport/store errors.
    pub fn import_cookie(&self, raw: &str) -> Result<(), Error> {
        let value = normalize_cookie_value(raw).ok_or_else(|| {
            Error::Credentials("empty or malformed REVEL_SESSION value".to_owned())
        })?;
        let previous = {
            let mut state = lock(&self.state);
            let previous = state.jar.clone();
            state.jar.insert(SESSION_COOKIE, value);
            previous
        };
        match self.check_session() {
            Ok(AuthState::Authenticated) => {
                let serialized = lock(&self.state).jar.to_json();
                self.credentials
                    .store(&serialized)
                    .map_err(Error::Credentials)?;
                Ok(())
            }
            Ok(AuthState::Anonymous | AuthState::Unknown) => {
                lock(&self.state).jar = previous;
                Err(Error::AuthRequired(AuthRequired::SessionExpired))
            }
            Err(err) => {
                lock(&self.state).jar = previous;
                Err(err)
            }
        }
    }

    /// Clears the in-memory jar and the stored credential.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Credentials`] when the store cannot be cleared.
    pub fn logout(&self) -> Result<(), Error> {
        {
            let mut state = lock(&self.state);
            state.jar = CookieJar::new();
            state.auth = AuthState::Anonymous;
        }
        self.credentials.clear().map_err(Error::Credentials)
    }

    /// `true` when the credential store holds a serialized jar. The
    /// value itself is never returned — callers get presence only.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Credentials`] when the store cannot be read.
    pub fn has_stored_credential(&self) -> Result<bool, Error> {
        self.credentials
            .load()
            .map(|value| value.is_some())
            .map_err(Error::Credentials)
    }

    /// `_TS` expiry hint (unix seconds) embedded in the session cookie,
    /// when present and parsable (spike #7). A hint only — the server
    /// decides the actual session lifetime, which is why liveness is
    /// always checked against `/settings`.
    #[must_use]
    pub fn session_expiry(&self) -> Option<i64> {
        lock(&self.state)
            .jar
            .get(SESSION_COOKIE)
            .and_then(CookieJar::session_expiry_unix)
    }

    /// Liveness check: `GET /settings` without following redirects.
    ///
    /// Returns the observed [`AuthState`]; `Anonymous` means the session
    /// is missing/expired. Transport failures and Turnstile challenges
    /// are errors.
    ///
    /// # Errors
    ///
    /// Returns transport, HTTP, or auth-challenge errors.
    pub fn check_session(&self) -> Result<AuthState, Error> {
        self.check_session_detail().map(|(state, _)| state)
    }

    /// [`Client::check_session`] that also returns the `/settings`
    /// response body so callers can derive session metadata (the
    /// account handle). The body is official-site HTML and never
    /// contains credential values.
    ///
    /// # Errors
    ///
    /// Same as [`Client::check_session`].
    pub fn check_session_detail(&self) -> Result<(AuthState, Vec<u8>), Error> {
        self.reload_credentials();
        let url = format!("{ATCODER_BASE}/settings");
        let mut request = HttpRequest::get(url);
        request.follow_redirects = false;
        let (response, sent_session) = self.dispatch(&request)?;
        let auth = classify_liveness(&response)?;
        {
            let mut state = lock(&self.state);
            state.auth = auth;
        }
        if auth == AuthState::Authenticated {
            self.persist_if_rotated(sent_session.as_deref());
        }
        Ok((auth, response.body))
    }

    /// Ensures the session is authenticated, running `check_session`
    /// when the state is not already `Authenticated`.
    ///
    /// # Errors
    ///
    /// [`Error::AuthRequired`] when the session is expired or a browser
    /// handoff is required.
    pub fn ensure_authenticated(&self) -> Result<(), Error> {
        match self.auth_state() {
            AuthState::Authenticated => Ok(()),
            AuthState::Unknown | AuthState::Anonymous => match self.check_session()? {
                AuthState::Authenticated => Ok(()),
                _ => Err(Error::AuthRequired(AuthRequired::SessionExpired)),
            },
        }
    }

    /// Sends one request with cookies attached and auth signals
    /// classified. No retries — callers own retry policy (the submit
    /// pipeline must never auto-retry, spike #8 §6).
    ///
    /// # Errors
    ///
    /// Transport errors and [`Error::AuthRequired`] on login redirects
    /// or Turnstile challenges. Cookie-rotation persistence is
    /// best-effort and never fails the send (issue #167).
    pub fn send(&self, request: &HttpRequest) -> Result<HttpResponse, Error> {
        let (response, sent_session) = self.dispatch(request)?;
        classify_response(&response)?;
        self.persist_if_rotated(sent_session.as_deref());
        Ok(response)
    }

    /// Fetches `url` as `kind`, serving from `cache` when fresh and
    /// storing successful responses. Concurrent fetches of the same
    /// cache key coalesce into one request.
    ///
    /// Retryable failures (transport errors, HTTP 429, HTTP 5xx) back off
    /// exponentially per [`RatePolicy`]; `Retry-After` is honoured. When
    /// retries are exhausted, a stale cache entry is served with
    /// `stale = true` (offline read path); otherwise the error surfaces.
    ///
    /// # Errors
    ///
    /// Auth errors, non-retryable HTTP errors, cache-store failures,
    /// and [`Error::RetriesExhausted`] when no stale cache entry
    /// exists. Credential-store rotation writes degrade to
    /// [`Client::credential_store_error`] and never fail the fetch
    /// (issue #167).
    pub fn fetch(
        &self,
        kind: DataKind,
        url: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<FetchOutcome, Error> {
        let key = kind.cache_key(url);
        self.flights
            .run(&key, || self.fetch_inner(kind, url, cache))
    }

    fn fetch_inner(
        &self,
        kind: DataKind,
        url: &str,
        cache: Option<&dyn ResponseCache>,
    ) -> Result<FetchOutcome, Error> {
        let key = kind.cache_key(url);
        let mut stale_hit: Option<CachedResponse> = None;
        if let Some(cache) = cache {
            if let Some(hit) = cache.lookup(&key)? {
                if hit.fresh {
                    return Ok(cached_outcome(url, &hit));
                }
                stale_hit = Some(hit);
            }
        }
        if kind.requires_auth() {
            self.ensure_authenticated()?;
        }

        let mut last_failure: Option<String> = None;
        let mut attempts = 0;
        for attempt in 1..=self.policy.max_attempts {
            attempts = attempt;
            self.rate.acquire();
            let request = HttpRequest::get(url.to_owned());
            match self.send(&request) {
                Ok(response) if is_retryable_status(response.status) => {
                    last_failure = Some(format!("http {}", response.status));
                    if attempt < self.policy.max_attempts {
                        sleep_before_retry(&self.policy, attempt, &response);
                    }
                }
                Ok(response) if !(200..300).contains(&response.status) => {
                    return Err(Error::HttpStatus {
                        status: response.status,
                        url: url.to_owned(),
                    });
                }
                Ok(response) => {
                    if let Some(cache) = cache {
                        cache.store(&key, url, kind, &response.body)?;
                    }
                    return Ok(FetchOutcome {
                        body: response.body,
                        url: url.to_owned(),
                        final_url: Some(response.url),
                        status: Some(response.status),
                        fetched_at: now_unix_millis(),
                        from_cache: false,
                        stale: false,
                    });
                }
                Err(Error::Transport(err)) => {
                    last_failure = Some(transport_reason(&err));
                    if attempt < self.policy.max_attempts {
                        std::thread::sleep(self.policy.backoff.delay(attempt));
                    }
                }
                Err(err) => return Err(err),
            }
        }

        if let Some(hit) = stale_hit {
            return Ok(cached_outcome(url, &hit).with_stale());
        }
        Err(Error::RetriesExhausted {
            url: url.to_owned(),
            attempts,
            reason: last_failure.unwrap_or_else(|| "unknown".to_owned()),
        })
    }

    /// Re-attempts the credential-store load while a previous load
    /// failed, so a transient store outage does not pin the client to
    /// anonymous mode for its lifetime (issues #95/#97). A jar that
    /// already carries a session cookie — e.g. from
    /// [`Client::import_cookie`] — is never replaced, and anonymous
    /// cookies accumulated from responses are kept when the store
    /// still yields no session.
    fn reload_credentials(&self) {
        if lock(&self.state).store_error.is_none() {
            return;
        }
        let (jar, store_error) = load_session_jar(&self.credentials);
        let mut state = lock(&self.state);
        state.store_error = store_error;
        if state.jar.get(SESSION_COOKIE).is_none() && jar.get(SESSION_COOKIE).is_some() {
            state.jar = jar;
        }
    }

    /// Injects the cookie header, dispatches through the transport, and
    /// applies `Set-Cookie` rotations to the in-memory jar. Returns the
    /// response plus the `REVEL_SESSION` value that was sent (for
    /// rotation detection).
    fn dispatch(&self, request: &HttpRequest) -> Result<(HttpResponse, Option<String>), Error> {
        let (request, sent_session) = {
            let state = lock(&self.state);
            let mut request = request.clone();
            if let Some(cookie) = state.jar.header_value() {
                request.headers.push(("cookie".to_owned(), cookie));
            }
            (request, state.jar.get(SESSION_COOKIE).map(str::to_owned))
        };
        let response = self.transport.send(&request).map_err(Error::Transport)?;
        {
            let mut state = lock(&self.state);
            let set_cookies: Vec<String> = response.set_cookies().map(str::to_owned).collect();
            state.jar.apply_response(&set_cookies);
        }
        Ok((response, sent_session))
    }

    /// Persists the jar when `REVEL_SESSION` rotated during this
    /// client's lifetime. Anonymous first-contact cookies are never
    /// persisted, so a stored credential cannot be clobbered by an
    /// unauthenticated fetch.
    ///
    /// Persistence is best-effort (issue #167): the response is
    /// already valid when this runs, so a store write failure is
    /// recorded via [`Client::credential_store_error`] instead of
    /// failing the request. While `store_error` is set the store is
    /// known-broken and further writes are skipped — otherwise every
    /// rotated fetch would re-pay the write bound (e.g. the 45s
    /// keychain timeout). [`Client::reload_credentials`] clears the
    /// error on the next successful load, re-arming persistence.
    fn persist_if_rotated(&self, sent_session: Option<&str>) {
        let serialized = {
            let state = lock(&self.state);
            let current = state.jar.get(SESSION_COOKIE);
            let rotated = current != sent_session;
            let should_persist =
                rotated && (sent_session.is_some() || state.auth == AuthState::Authenticated);
            if !should_persist || state.store_error.is_some() {
                return;
            }
            state.jar.to_json()
        };
        if let Err(err) = self.credentials.store(&serialized) {
            lock(&self.state).store_error = Some(err);
        }
    }
}

/// Loads the stored session jar, degrading to an empty jar plus a
/// recorded error when the store cannot be read or the payload is not
/// a serialized jar (issue #97). The error string never contains
/// credential material — store backends describe failures, not values.
fn load_session_jar<C: CredentialStore>(credentials: &C) -> (CookieJar, Option<String>) {
    match credentials.load() {
        Ok(Some(serialized)) => match CookieJar::from_json(&serialized) {
            Ok(jar) => (jar, None),
            Err(err) => (
                CookieJar::new(),
                Some(format!("stored credential is unreadable: {err}")),
            ),
        },
        Ok(None) => (CookieJar::new(), None),
        Err(err) => (CookieJar::new(), Some(err)),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn cached_outcome(url: &str, hit: &CachedResponse) -> FetchOutcome {
    FetchOutcome {
        body: hit.body.clone(),
        url: url.to_owned(),
        final_url: None,
        status: None,
        fetched_at: hit.fetched_at,
        from_cache: true,
        stale: !hit.fresh,
    }
}

impl FetchOutcome {
    fn with_stale(mut self) -> Self {
        self.stale = true;
        self
    }
}

fn is_retryable_status(status: u16) -> bool {
    status == 429 || (500..600).contains(&status)
}

fn transport_reason(err: &TransportError) -> String {
    match err {
        TransportError::Timeout => "timeout".to_owned(),
        TransportError::Connect(reason) => format!("connect failed: {reason}"),
        TransportError::Request(reason) => reason.clone(),
        TransportError::Io(err) => err.to_string(),
    }
}

/// Backs off before retry `attempt`, honouring `Retry-After` (seconds)
/// when present and larger than the computed delay.
fn sleep_before_retry(policy: &RatePolicy, attempt: u32, response: &HttpResponse) {
    let mut delay = policy.backoff.delay(attempt);
    if let Some(seconds) = response
        .header("retry-after")
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        delay = delay.max(Duration::from_secs(seconds).min(policy.backoff.max));
    }
    std::thread::sleep(delay);
}

/// Classifies a liveness response: 200 → authenticated, redirect to
/// `/login` → anonymous, Turnstile → browser handoff, anything else is
/// an HTTP error (a `/settings` page that is neither is a site change,
/// not a silent logout).
fn classify_liveness(response: &HttpResponse) -> Result<AuthState, Error> {
    if is_turnstile_challenge(&response.body) {
        return Err(Error::AuthRequired(AuthRequired::BrowserHandoff));
    }
    if response.status == 200 {
        return Ok(AuthState::Authenticated);
    }
    if is_login_redirect(response) {
        return Ok(AuthState::Anonymous);
    }
    Err(Error::HttpStatus {
        status: response.status,
        url: response.url.clone(),
    })
}

/// Detects Cloudflare Turnstile markers. Never bypassed (spike #7).
#[must_use]
pub fn is_turnstile_challenge(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body);
    text.contains("cf-challenge")
        || text.contains("challenges.cloudflare.com")
        || text.contains("cf-turnstile")
}

/// `true` when the response is a redirect whose target is `/login`
/// (absolute or relative).
#[must_use]
pub fn is_login_redirect(response: &HttpResponse) -> bool {
    if let Some(location) = response.location() {
        if is_login_location(location) {
            return true;
        }
    }
    is_login_location(&response.url)
}

fn is_login_location(target: &str) -> bool {
    let path = match target.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map_or("", |(_, path)| path),
        None => target.strip_prefix('/').unwrap_or(target),
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    path == "login" || path.starts_with("login/")
}

/// Classifies auth signals on a completed response; returns the
/// response for further handling when benign.
fn classify_response(response: &HttpResponse) -> Result<(), Error> {
    if is_turnstile_challenge(&response.body) {
        return Err(Error::AuthRequired(AuthRequired::BrowserHandoff));
    }
    if is_login_redirect(response) {
        return Err(Error::AuthRequired(AuthRequired::SessionExpired));
    }
    Ok(())
}

/// Normalizes a pasted cookie value: accepts `REVEL_SESSION=<v>`,
/// `Cookie: REVEL_SESSION=<v>`, or the bare value. Rejects empty or
/// whitespace-bearing values.
fn normalize_cookie_value(raw: &str) -> Option<String> {
    let mut value = raw.trim();
    if value.len() >= "cookie:".len() && value[.."cookie:".len()].eq_ignore_ascii_case("cookie:") {
        value = value["cookie:".len()..].trim();
    }
    if let Some((name, rest)) = value.split_once('=') {
        if name.trim().eq_ignore_ascii_case(SESSION_COOKIE) {
            value = rest;
        }
    }
    // Drop trailing attributes when a full `Set-Cookie`-style string was
    // pasted instead of just the value.
    value = value.split(';').next().unwrap_or(value).trim();
    if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::{BoundedCredentialStore, MemoryStore};
    use crate::policy::BackoffPolicy;
    use crate::transport::HttpRequest;
    use std::collections::VecDeque;
    use std::sync::Mutex as StdMutex;

    /// Scripted transport: pops queued responses, records requests.
    struct MockTransport {
        responses: StdMutex<VecDeque<HttpResponse>>,
        requests: StdMutex<Vec<HttpRequest>>,
    }

    impl MockTransport {
        fn new(responses: Vec<HttpResponse>) -> Self {
            Self {
                responses: StdMutex::new(responses.into()),
                requests: StdMutex::new(Vec::new()),
            }
        }

        fn request_count(&self) -> usize {
            lock(&self.requests).len()
        }

        fn last_cookie(&self) -> Option<String> {
            lock(&self.requests).last().and_then(|req| {
                req.headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("cookie"))
                    .map(|(_, value)| value.clone())
            })
        }
    }

    impl Transport for MockTransport {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
            lock(&self.requests).push(request.clone());
            lock(&self.responses)
                .pop_front()
                .ok_or_else(|| TransportError::Request("mock exhausted".to_owned()))
        }
    }

    fn response(status: u16, url: &str, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            url: url.to_owned(),
            headers: vec![("content-type".to_owned(), "text/html".to_owned())],
            body: body.as_bytes().to_vec(),
        }
    }

    fn ok(url: &str) -> HttpResponse {
        response(200, url, "<html>ok</html>")
    }

    /// In-memory [`ResponseCache`] for fetch-path tests.
    struct MemCache(Mutex<Option<CachedResponse>>);

    impl ResponseCache for MemCache {
        fn lookup(&self, _key: &str) -> Result<Option<CachedResponse>, Error> {
            Ok(lock(&self.0).clone())
        }

        fn store(&self, _key: &str, url: &str, _kind: DataKind, body: &[u8]) -> Result<(), Error> {
            *lock(&self.0) = Some(CachedResponse {
                body: body.to_vec(),
                url: url.to_owned(),
                fetched_at: 0,
                content_hash: String::new(),
                fresh: true,
            });
            Ok(())
        }
    }

    /// Store whose `load` fails while `fail_load` is set; `store`/
    /// `clear` always delegate (issue #97 regression tests). The flag
    /// is shared so tests can flip it after the store moves into a
    /// client.
    struct FlakyStore {
        inner: MemoryStore,
        fail_load: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl FlakyStore {
        fn new() -> Self {
            Self {
                inner: MemoryStore::new(),
                fail_load: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            }
        }

        fn failing() -> Self {
            let store = Self::new();
            store.set_failing(true);
            store
        }

        fn fail_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
            self.fail_load.clone()
        }

        fn set_failing(&self, failing: bool) {
            self.fail_load
                .store(failing, std::sync::atomic::Ordering::Relaxed);
        }
    }

    impl CredentialStore for FlakyStore {
        fn load(&self) -> Result<Option<String>, String> {
            if self.fail_load.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("keychain unavailable".to_owned());
            }
            self.inner.load()
        }

        fn store(&self, serialized: &str) -> Result<(), String> {
            self.inner.store(serialized)
        }

        fn clear(&self) -> Result<(), String> {
            self.inner.clear()
        }
    }

    /// Store whose `store` fails while `fail_store` is set; `load` and
    /// `clear` delegate (issue #167 regression tests). Write attempts
    /// are counted so tests can prove persistence is suspended while
    /// the store stays broken.
    struct WriteFailStore {
        inner: MemoryStore,
        fail_store: std::sync::Arc<std::sync::atomic::AtomicBool>,
        writes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl WriteFailStore {
        fn failing() -> Self {
            Self {
                inner: MemoryStore::new(),
                fail_store: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
                writes: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }
        }

        fn fail_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
            self.fail_store.clone()
        }

        fn writes(&self) -> usize {
            self.writes.load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    impl CredentialStore for WriteFailStore {
        fn load(&self) -> Result<Option<String>, String> {
            self.inner.load()
        }

        fn store(&self, serialized: &str) -> Result<(), String> {
            self.writes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if self.fail_store.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("keychain write unavailable".to_owned());
            }
            self.inner.store(serialized)
        }

        fn clear(&self) -> Result<(), String> {
            self.inner.clear()
        }
    }

    fn client(transport: MockTransport, store: MemoryStore) -> Client<MockTransport, MemoryStore> {
        Client::with_policy(
            transport,
            store,
            RatePolicy {
                min_interval: Duration::ZERO,
                max_attempts: 3,
                backoff: BackoffPolicy {
                    base: Duration::from_millis(1),
                    max: Duration::from_millis(10),
                },
            },
        )
    }

    #[test]
    fn check_session_200_marks_authenticated_and_sends_cookie() {
        let transport = MockTransport::new(vec![ok("https://atcoder.jp/settings")]);
        let store = MemoryStore::new();
        store
            .store(r#"{"REVEL_SESSION":"sess-value"}"#)
            .expect("seed store");
        let client = client(transport, store);
        assert_eq!(client.auth_state(), AuthState::Unknown);
        assert_eq!(
            client.check_session().expect("check"),
            AuthState::Authenticated
        );
        // The stored cookie was attached to the liveness request.
        assert_eq!(
            client.transport.last_cookie().as_deref(),
            Some("REVEL_SESSION=sess-value")
        );
    }

    #[test]
    fn check_session_login_redirect_marks_anonymous() {
        let mut redirect = response(302, "https://atcoder.jp/settings", "");
        redirect.headers.push((
            "location".to_owned(),
            "/login?continue=https%3A%2F%2Fatcoder.jp%2Fsettings".to_owned(),
        ));
        let transport = MockTransport::new(vec![redirect]);
        let client = client(transport, MemoryStore::new());
        assert_eq!(client.check_session().expect("check"), AuthState::Anonymous);
    }

    #[test]
    fn turnstile_page_is_browser_handoff() {
        let transport = MockTransport::new(vec![response(
            200,
            "https://atcoder.jp/login",
            r#"<div class="cf-challenge" data-sitekey="0x4"></div>"#,
        )]);
        let client = client(transport, MemoryStore::new());
        let err = client.check_session().expect_err("must fail");
        assert!(matches!(
            err,
            Error::AuthRequired(AuthRequired::BrowserHandoff)
        ));
    }

    #[test]
    fn send_flags_turnstile_and_login_redirect() {
        let transport = MockTransport::new(vec![
            response(
                200,
                "https://atcoder.jp/contests/abc001",
                r#"<script src="https://challenges.cloudflare.com/turnstile/v0/api.js"></script>"#,
            ),
            response(200, "https://atcoder.jp/x", "ok"),
        ]);
        let client = client(transport, MemoryStore::new());
        let err = client
            .send(&HttpRequest::get("https://atcoder.jp/contests/abc001"))
            .expect_err("turnstile");
        assert!(matches!(
            err,
            Error::AuthRequired(AuthRequired::BrowserHandoff)
        ));
        client
            .send(&HttpRequest::get("https://atcoder.jp/x"))
            .expect("benign");
    }

    #[test]
    fn rotated_session_cookie_is_persisted() {
        let mut rotated = ok("https://atcoder.jp/contests/abc001");
        rotated.headers.push((
            "set-cookie".to_owned(),
            "REVEL_SESSION=rotated-value; Path=/; HttpOnly".to_owned(),
        ));
        let transport = MockTransport::new(vec![ok("https://atcoder.jp/settings"), rotated]);
        let store = MemoryStore::new();
        store
            .store(r#"{"REVEL_SESSION":"old-value"}"#)
            .expect("seed");
        let client = client(transport, store);
        client.ensure_authenticated().expect("auth");
        client
            .send(&HttpRequest::get("https://atcoder.jp/contests/abc001"))
            .expect("send");
        let persisted = client.credentials.load().expect("load").expect("stored");
        assert!(persisted.contains("rotated-value"), "{persisted}");
        assert!(!persisted.contains("old-value"));
    }

    #[test]
    fn anonymous_set_cookie_is_not_persisted() {
        let mut resp = ok("https://atcoder.jp/contests");
        resp.headers.push((
            "set-cookie".to_owned(),
            "REVEL_SESSION=anon; Path=/".to_owned(),
        ));
        let transport = MockTransport::new(vec![resp]);
        let store = MemoryStore::new();
        let client = client(transport, store);
        client
            .send(&HttpRequest::get("https://atcoder.jp/contests"))
            .expect("send");
        assert!(client.credentials.load().expect("load").is_none());
    }

    #[test]
    fn import_cookie_verifies_and_stores() {
        let transport = MockTransport::new(vec![ok("https://atcoder.jp/settings")]);
        let store = MemoryStore::new();
        let client = client(transport, store);
        client
            .import_cookie("REVEL_SESSION=pasted%00value")
            .expect("import");
        assert_eq!(client.auth_state(), AuthState::Authenticated);
        let persisted = client.credentials.load().expect("load").expect("stored");
        assert!(persisted.contains("pasted%00value"));
    }

    #[test]
    fn import_cookie_rejects_on_anonymous_check() {
        let mut redirect = response(302, "https://atcoder.jp/settings", "");
        redirect
            .headers
            .push(("location".to_owned(), "/login".to_owned()));
        let transport = MockTransport::new(vec![redirect]);
        let client = client(transport, MemoryStore::new());
        let err = client.import_cookie("badvalue").expect_err("reject");
        assert!(matches!(
            err,
            Error::AuthRequired(AuthRequired::SessionExpired)
        ));
        assert_eq!(client.auth_state(), AuthState::Anonymous);
    }

    #[test]
    fn fetch_serves_fresh_cache_without_transport() {
        let transport = MockTransport::new(vec![]);
        let client = client(transport, MemoryStore::new());
        let cache = MemCache(Mutex::new(Some(CachedResponse {
            body: b"cached".to_vec(),
            url: "https://atcoder.jp/contests".to_owned(),
            fetched_at: 42,
            content_hash: "h".to_owned(),
            fresh: true,
        })));
        let outcome = client
            .fetch(
                DataKind::ContestList,
                "https://atcoder.jp/contests",
                Some(&cache),
            )
            .expect("fetch");
        assert!(outcome.from_cache);
        assert!(!outcome.stale);
        assert_eq!(outcome.fetched_at, 42);
        assert_eq!(client.transport.request_count(), 0);
    }

    #[test]
    fn fetch_stores_successful_response() {
        let transport = MockTransport::new(vec![ok("https://atcoder.jp/contests")]);
        let client = client(transport, MemoryStore::new());
        let cache = MemCache(Mutex::new(None));
        let outcome = client
            .fetch(
                DataKind::ContestList,
                "https://atcoder.jp/contests",
                Some(&cache),
            )
            .expect("fetch");
        assert!(!outcome.from_cache);
        assert_eq!(outcome.body, b"<html>ok</html>");
        assert!(lock(&cache.0).is_some());
    }

    #[test]
    fn fetch_retries_5xx_then_succeeds() {
        let transport = MockTransport::new(vec![
            response(500, "https://atcoder.jp/contests", "err"),
            response(503, "https://atcoder.jp/contests", "err"),
            ok("https://atcoder.jp/contests"),
        ]);
        let client = client(transport, MemoryStore::new());
        let outcome = client
            .fetch(DataKind::ContestList, "https://atcoder.jp/contests", None)
            .expect("fetch");
        assert!(!outcome.from_cache);
        assert_eq!(client.transport.request_count(), 3);
    }

    #[test]
    fn fetch_serves_stale_cache_when_transport_fails() {
        let transport = MockTransport::new(vec![]);
        let client = client(transport, MemoryStore::new());
        let cache = MemCache(Mutex::new(Some(CachedResponse {
            body: b"stale".to_vec(),
            url: "https://atcoder.jp/contests".to_owned(),
            fetched_at: 7,
            content_hash: "h".to_owned(),
            fresh: false,
        })));
        let outcome = client
            .fetch(
                DataKind::ContestList,
                "https://atcoder.jp/contests",
                Some(&cache),
            )
            .expect("stale fallback");
        assert!(outcome.from_cache);
        assert!(outcome.stale);
        assert_eq!(outcome.body, b"stale");
        // 3 attempts (policy.max_attempts) all failed on empty mock.
        assert_eq!(client.transport.request_count(), 3);
    }

    #[test]
    fn fetch_auth_kind_runs_liveness_then_fetches() {
        let transport = MockTransport::new(vec![
            ok("https://atcoder.jp/settings"),
            ok("https://atcoder.jp/contests/abc001/standings"),
        ]);
        let client = client(transport, MemoryStore::new());
        let outcome = client
            .fetch(
                DataKind::Standings,
                "https://atcoder.jp/contests/abc001/standings",
                None,
            )
            .expect("fetch");
        assert!(!outcome.from_cache);
        assert_eq!(client.transport.request_count(), 2);
    }

    #[test]
    fn fetch_auth_kind_without_session_fails() {
        let mut redirect = response(302, "https://atcoder.jp/settings", "");
        redirect
            .headers
            .push(("location".to_owned(), "/login".to_owned()));
        let transport = MockTransport::new(vec![redirect]);
        let client = client(transport, MemoryStore::new());
        let err = client
            .fetch(
                DataKind::Standings,
                "https://atcoder.jp/contests/abc001/standings",
                None,
            )
            .expect_err("must fail");
        assert!(matches!(
            err,
            Error::AuthRequired(AuthRequired::SessionExpired)
        ));
    }

    #[test]
    fn is_login_location_variants() {
        assert!(is_login_location("/login"));
        assert!(is_login_location("/login?continue=%2F"));
        assert!(is_login_location("https://atcoder.jp/login?x=1"));
        assert!(!is_login_location("/contests/abc001"));
        assert!(!is_login_location("https://atcoder.jp/"));
        assert!(!is_login_location("loginpage"));
    }

    // -- issue #97: credential-store failure degrades to anonymous --

    #[test]
    fn store_load_failure_degrades_to_anonymous() {
        let transport = MockTransport::new(vec![ok("https://atcoder.jp/contests")]);
        let store = FlakyStore::failing();
        let client = Client::with_policy(
            transport,
            store,
            RatePolicy {
                min_interval: Duration::ZERO,
                max_attempts: 1,
                backoff: BackoffPolicy::default(),
            },
        );
        // Construction succeeds anonymously and records the failure.
        assert_eq!(
            client.credential_store_error().as_deref(),
            Some("keychain unavailable")
        );
        // A live store read still reports the failure.
        assert!(matches!(
            client.has_stored_credential(),
            Err(Error::Credentials(_))
        ));
        // Public fetches work without any credential.
        let outcome = client
            .fetch(DataKind::ContestList, "https://atcoder.jp/contests", None)
            .expect("anonymous fetch");
        assert!(!outcome.from_cache);
        assert_eq!(client.transport.last_cookie(), None);
    }

    #[test]
    fn auth_required_fetch_fails_closed_when_store_broken() {
        let mut redirect = response(302, "https://atcoder.jp/settings", "");
        redirect
            .headers
            .push(("location".to_owned(), "/login".to_owned()));
        let transport = MockTransport::new(vec![redirect]);
        let client = Client::with_policy(
            transport,
            FlakyStore::failing(),
            RatePolicy {
                min_interval: Duration::ZERO,
                max_attempts: 1,
                backoff: BackoffPolicy::default(),
            },
        );
        let err = client
            .fetch(
                DataKind::Standings,
                "https://atcoder.jp/contests/abc001/standings",
                None,
            )
            .expect_err("auth-required fetch must not go anonymous");
        assert!(matches!(
            err,
            Error::AuthRequired(AuthRequired::SessionExpired)
        ));
        // The liveness probe ran (reload retried the store, then
        // /settings answered anonymous) — exactly one request.
        assert_eq!(client.transport.request_count(), 1);
    }

    #[test]
    fn recovered_store_restores_session_on_next_check() {
        let store = FlakyStore::failing();
        let fail_flag = store.fail_flag();
        store
            .inner
            .store(r#"{"REVEL_SESSION":"sess-value"}"#)
            .expect("seed");
        let transport = MockTransport::new(vec![ok("https://atcoder.jp/settings")]);
        let client = Client::with_policy(
            transport,
            store,
            RatePolicy {
                min_interval: Duration::ZERO,
                max_attempts: 1,
                backoff: BackoffPolicy::default(),
            },
        );
        assert!(client.credential_store_error().is_some());
        // The store recovers; the next liveness check reloads the jar
        // and authenticates with the stored cookie.
        fail_flag.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            client.check_session().expect("check"),
            AuthState::Authenticated
        );
        assert_eq!(client.credential_store_error(), None);
        assert_eq!(
            client.transport.last_cookie().as_deref(),
            Some("REVEL_SESSION=sess-value")
        );
    }

    #[test]
    fn corrupt_stored_jar_degrades_to_anonymous() {
        let store = MemoryStore::new();
        store.store("not-a-jar").expect("seed");
        let transport = MockTransport::new(vec![ok("https://atcoder.jp/contests")]);
        let client = Client::with_policy(
            transport,
            store,
            RatePolicy {
                min_interval: Duration::ZERO,
                max_attempts: 1,
                backoff: BackoffPolicy::default(),
            },
        );
        assert!(
            client
                .credential_store_error()
                .expect("corrupt payload recorded")
                .contains("unreadable")
        );
        client
            .fetch(DataKind::ContestList, "https://atcoder.jp/contests", None)
            .expect("anonymous fetch");
    }

    // -- issue #106: a blocked credential store cannot hang the client --

    /// Store that parks inside every operation, simulating a keychain
    /// call waiting on a user authorization prompt.
    struct ParkedStore;

    impl CredentialStore for ParkedStore {
        fn load(&self) -> Result<Option<String>, String> {
            std::thread::sleep(Duration::from_secs(30));
            Ok(None)
        }

        fn store(&self, _serialized: &str) -> Result<(), String> {
            std::thread::sleep(Duration::from_secs(30));
            Ok(())
        }

        fn clear(&self) -> Result<(), String> {
            std::thread::sleep(Duration::from_secs(30));
            Ok(())
        }
    }

    #[test]
    fn hung_store_times_out_and_degrades_to_anonymous() {
        let mut redirect = response(302, "https://atcoder.jp/settings", "");
        redirect
            .headers
            .push(("location".to_owned(), "/login".to_owned()));
        let transport = MockTransport::new(vec![ok("https://atcoder.jp/contests"), redirect]);
        let store = BoundedCredentialStore::with_timeouts(
            ParkedStore,
            Duration::from_millis(50),
            Duration::from_millis(50),
        );
        let client = Client::with_policy(
            transport,
            store,
            RatePolicy {
                min_interval: Duration::ZERO,
                max_attempts: 1,
                backoff: BackoffPolicy::default(),
            },
        );
        // Construction returns after the read bound, recording the
        // timeout as the store error (same surface as issue #97).
        let err = client
            .credential_store_error()
            .expect("timeout recorded as store error");
        assert!(err.contains("timed out"), "unexpected error: {err}");
        // Public fetches still work anonymously.
        client
            .fetch(DataKind::ContestList, "https://atcoder.jp/contests", None)
            .expect("anonymous fetch");
        // Auth-required fetches fail closed: the liveness re-check hits
        // the read bound again, sees the anonymous redirect, and
        // refuses — all within bounded time.
        let err = client
            .fetch(
                DataKind::Standings,
                "https://atcoder.jp/contests/abc001/standings",
                None,
            )
            .expect_err("auth-required fetch must fail closed");
        assert!(matches!(
            err,
            Error::AuthRequired(AuthRequired::SessionExpired)
        ));
    }

    #[test]
    fn hung_store_write_times_out_instead_of_hanging() {
        let transport = MockTransport::new(vec![]);
        let store = BoundedCredentialStore::with_timeouts(
            ParkedStore,
            Duration::from_millis(50),
            Duration::from_millis(50),
        );
        let client = Client::with_policy(
            transport,
            store,
            RatePolicy {
                min_interval: Duration::ZERO,
                max_attempts: 1,
                backoff: BackoffPolicy::default(),
            },
        );
        // `logout` clears the stored credential; the write bound turns
        // a parked backend into an explicit error, never a hang or a
        // false success.
        let err = client.logout().expect_err("clear must time out");
        assert!(matches!(err, Error::Credentials(_)));
    }

    // -- issue #167: a failed rotation persist never fails the fetch --

    fn rotated_response(url: &str, value: &str) -> HttpResponse {
        let mut resp = ok(url);
        resp.headers.push((
            "set-cookie".to_owned(),
            format!("REVEL_SESSION={value}; Path=/"),
        ));
        resp
    }

    #[test]
    fn anonymous_rotation_persist_failure_does_not_fail_fetch() {
        let transport = MockTransport::new(vec![
            rotated_response("https://atcoder.jp/contests", "anon-1"),
            rotated_response("https://atcoder.jp/contests/abc001", "anon-2"),
            rotated_response("https://atcoder.jp/contests/abc002", "anon-3"),
            ok("https://atcoder.jp/settings"),
            rotated_response("https://atcoder.jp/contests/abc003", "anon-4"),
        ]);
        let store = WriteFailStore::failing();
        let fail_flag = store.fail_flag();
        let client = Client::with_policy(
            transport,
            store,
            RatePolicy {
                min_interval: Duration::ZERO,
                max_attempts: 1,
                backoff: BackoffPolicy::default(),
            },
        );
        // First contact: the anonymous Set-Cookie enters the jar and
        // is not persisted (no session cookie was sent).
        client
            .fetch(DataKind::ContestList, "https://atcoder.jp/contests", None)
            .expect("first fetch");
        assert_eq!(client.credentials.writes(), 0);
        // The cookie is now sent; the rotation cannot be persisted, but
        // the fetch itself must still succeed and the failure must be
        // recorded as a store error (issue #167).
        let outcome = client
            .fetch(
                DataKind::ContestList,
                "https://atcoder.jp/contests/abc001",
                None,
            )
            .expect("fetch must not fail on persist error");
        assert!(!outcome.from_cache);
        assert_eq!(client.credentials.writes(), 1);
        assert_eq!(
            client.credential_store_error().as_deref(),
            Some("keychain write unavailable")
        );
        // While the store stays broken, further rotations do not
        // re-attempt the write — every fetch would otherwise re-pay
        // the write bound.
        client
            .fetch(
                DataKind::ContestList,
                "https://atcoder.jp/contests/abc002",
                None,
            )
            .expect("fetch with suspended persist");
        assert_eq!(client.credentials.writes(), 1);
        // Once the store recovers, the next liveness check reloads
        // successfully, clears the recorded error, and re-arms
        // persistence: the next rotation is written again.
        fail_flag.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            client.check_session().expect("check"),
            AuthState::Authenticated
        );
        assert_eq!(client.credential_store_error(), None);
        client
            .fetch(
                DataKind::ContestList,
                "https://atcoder.jp/contests/abc003",
                None,
            )
            .expect("fetch after store recovery");
        assert_eq!(client.credentials.writes(), 2);
        let persisted = client
            .credentials
            .inner
            .load()
            .expect("load")
            .expect("stored");
        assert!(persisted.contains("anon-4"), "{persisted}");
    }
}
