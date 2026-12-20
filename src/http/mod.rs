//! Synchronous `AtCoder` HTTP client (`ureq`, no async runtime).
//!
//! Owns the cookie jar (`REVEL_SESSION` rotation is persisted back to
//! `.ac/credentials/`), classifies login redirects and Cloudflare
//! challenge pages, and exposes the small request surface the
//! commands need. Cookie values never appear in errors or logs.
//!
//! Submodules: [`classify`] (challenge/login classification),
//! [`jar`] (cookie jar + credential normalization), and
//! [`resolver`] (deadline-bounded DNS).

pub mod classify;
pub mod jar;
mod resolver;

use std::sync::Mutex;
use std::time::Duration;

use crate::error::{AppError, Result};
use crate::state::Project;

use classify::{classify_liveness, classify_response};
use jar::{CookieJar, normalize_cookie};

/// `AtCoder` origin; all endpoints are relative to this.
pub const ATCODER_BASE: &str = "https://atcoder.jp";

/// `User-Agent` sent on every request.
pub const USER_AGENT: &str = concat!("ac/", env!("CARGO_PKG_VERSION"));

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
    project: Project,
    /// Whether a session credential existed at load time; anonymous
    /// first-contact cookies are never persisted over nothing.
    had_stored: bool,
    /// Login generation this client loaded (or imported); rotation
    /// writes are skipped when the stored file has moved on to a
    /// different login.
    generation: Mutex<Option<String>>,
    authed: Mutex<AuthState>,
}

impl Client {
    /// Builds a client for `project`, loading any stored session.
    pub fn new(project: Project) -> Self {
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
        Self {
            follow,
            no_follow,
            jar: Mutex::new(jar),
            had_stored: stored.is_some(),
            generation: Mutex::new(stored.and_then(|info| info.generation)),
            authed: Mutex::new(AuthState::Unknown),
            project,
        }
    }

    /// The project this client writes credentials into.
    #[must_use]
    pub fn project(&self) -> &Project {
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
        let response = self.get_no_redirect(&format!("{ATCODER_BASE}/settings"))?;
        let state = classify_liveness(&response)?;
        *self
            .authed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = state;
        self.persist_if_rotated();
        Ok((state, response))
    }

    /// Ensures an authenticated session; `Anonymous` maps to a
    /// user-fixable "run ac login" error.
    ///
    /// # Errors
    ///
    /// [`AppError::usage`] when not authenticated.
    pub fn ensure_authenticated(&self) -> Result<()> {
        match self.auth_state() {
            AuthState::Authenticated => Ok(()),
            AuthState::Unknown | AuthState::Anonymous => match self.check_session() {
                Ok((AuthState::Authenticated, _)) => Ok(()),
                Ok(_) => Err(AppError::usage(
                    "not logged in to AtCoder; run `ac login` first",
                )),
                Err(err) => Err(err),
            },
        }
    }

    /// Verifies a `REVEL_SESSION` candidate against `/settings` and,
    /// on success, stores it as the project credential, returning the
    /// new login generation (`None` when no cookie was stored) for
    /// conditional follow-up writes.
    ///
    /// # Errors
    ///
    /// [`AppError::usage`] when the candidate is rejected.
    pub fn import_session(&self, cookie: &str) -> Result<Option<String>> {
        let value = normalize_cookie(cookie)
            .ok_or_else(|| AppError::usage("empty or malformed session cookie value"))?;
        {
            let mut jar = self
                .jar
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            jar.insert(SESSION_COOKIE, &value);
        }
        match self.check_session() {
            Ok((AuthState::Authenticated, _)) => {
                let session = {
                    let jar = self
                        .jar
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    jar.session().map(str::to_owned)
                };
                // A freshly imported credential starts a new
                // generation and never inherits the previous
                // account's `handle`. Returns the generation so
                // callers can bind follow-up writes (handle attach)
                // to this login.
                let generation = match session {
                    Some(session) => {
                        let generation = crate::state::save_new_session(self.project(), &session)?;
                        *self
                            .generation
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(generation.clone());
                        Some(generation)
                    }
                    None => None,
                };
                Ok(generation)
            }
            Ok(_) => {
                let mut jar = self
                    .jar
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                jar.remove(SESSION_COOKIE);
                Err(AppError::usage("AtCoder rejected the session"))
            }
            Err(err) => {
                let mut jar = self
                    .jar
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                jar.remove(SESSION_COOKIE);
                Err(err)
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

    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
        follow: bool,
    ) -> Result<Response> {
        let agent = if follow {
            &self.follow
        } else {
            &self.no_follow
        };
        let cookie = {
            let jar = self
                .jar
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            jar.header_value()
        };
        let mut req = match method {
            "GET" => agent.get(url),
            "POST" => agent.post(url),
            _ => unreachable!("unsupported method {method}"),
        };
        for (name, value) in headers {
            req = req.set(name, value);
        }
        if let Some(cookie) = cookie {
            req = req.set("Cookie", &cookie);
        }
        let result = match body {
            Some(bytes) => req.send_bytes(&bytes),
            None if method == "POST" => req.send_bytes(&[]),
            None => req.call(),
        };
        // ureq reports >=400 as Error::Status but the response is
        // still inspectable — keep it.
        let response = match result {
            Ok(resp) | Err(ureq::Error::Status(_, resp)) => resp,
            Err(ureq::Error::Transport(err)) => {
                return Err(AppError::env(format!("request to {url} failed: {err}")));
            }
        };
        let status = response.status();
        let effective_url = response.get_url().to_owned();
        let mut headers: Vec<(String, String)> = Vec::new();
        for name in response.headers_names() {
            for value in response.all(&name) {
                headers.push((name.clone(), value.to_owned()));
            }
        }
        // Body read gets its own total deadline on top of the per-read
        // socket timeout: a server trickling one byte per interval
        // would otherwise stay under every per-operation timeout
        // forever.
        let mut body = Vec::new();
        {
            use std::io::Read as _;
            let deadline = std::time::Instant::now() + REQUEST_TIMEOUT;
            let mut reader = response.into_reader();
            let mut chunk = [0u8; 8192];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => body.extend_from_slice(&chunk[..n]),
                    Err(e) => {
                        return Err(AppError::env(format!(
                            "cannot read response from {url}: {e}"
                        )));
                    }
                }
                if std::time::Instant::now() >= deadline {
                    return Err(AppError::env(format!(
                        "response body from {url} exceeded {}s",
                        REQUEST_TIMEOUT.as_secs()
                    )));
                }
            }
        }
        let parsed = Response {
            status,
            url: effective_url,
            headers,
            body,
        };
        {
            let mut jar = self
                .jar
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for cookie in parsed.set_cookies() {
                jar.apply_set_cookie(cookie);
            }
        }
        classify_response(&parsed)?;
        self.persist_if_rotated();
        Ok(parsed)
    }

    /// Persists the jar when `REVEL_SESSION` exists and either a
    /// credential was already stored or the session is authenticated —
    /// anonymous first-contact cookies never clobber storage. The
    /// compare-and-write runs under the credentials lock and only
    /// applies while the stored file still belongs to this client's
    /// login generation: a client loaded before `ac logout` or a new
    /// `ac login` can never resurrect or overwrite the newer
    /// credential, and cookie rotation within the same login keeps
    /// matching because the generation survives it.
    fn persist_if_rotated(&self) {
        let should = {
            let jar = self
                .jar
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            jar.session().is_some()
                && (self.had_stored || self.auth_state() == AuthState::Authenticated)
        };
        if !should {
            return;
        }
        let session = {
            let jar = self
                .jar
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            jar.session().map(str::to_owned)
        };
        let generation = self
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(session) = session {
            let _ = crate::state::rotate_session(self.project(), &session, generation.as_deref());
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
mod tests {
    use super::*;

    #[test]
    fn form_encoding() {
        assert_eq!(encode("a b&c=d"), "a%20b%26c%3Dd");
        assert_eq!(encode("rust (1.85)"), "rust%20%281.85%29");
    }
}
