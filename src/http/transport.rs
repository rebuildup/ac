//! Request transport for [`Client`]: the ureq call, `Set-Cookie`
//! application, and credential-rotation persistence.
//!
//! Split from `mod.rs` to keep both files under the 500-line cap.
//! Methods the parent module's `Client` API calls back into are
//! `pub(super)`.

use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::error::{AppError, Result};

use super::classify::classify_response;
use super::{AuthState, Client, REQUEST_TIMEOUT, Response, SESSION_COOKIE, read_body};

/// Statuses worth retrying on idempotent `GET`s: rate limiting and
/// transient upstream failures. `POST`s never retry (submit/login
/// must not double-fire).
const RETRYABLE_STATUS: &[u16] = &[429, 500, 502, 503, 504];
/// Extra attempts after the first response.
const MAX_RETRIES: u32 = 3;
/// Fallback backoff base when `Retry-After` is absent.
const RETRY_BASE: Duration = Duration::from_millis(500);
/// Cap on a server-supplied `Retry-After` delay.
const RETRY_AFTER_MAX: Duration = Duration::from_secs(15);

impl Client {
    /// Shared `GET`/`POST` dispatch: attaches the jar's cookie header,
    /// applies `Set-Cookie` rotations, and persists a rotated
    /// `REVEL_SESSION` under the generation guard.
    ///
    /// # Errors
    ///
    /// Transport failure, environment error, or challenge-page
    /// classification.
    pub(super) fn request(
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
        let idempotent = method == "GET";
        let mut attempt = 0u32;
        loop {
            // `sent_session` is the cookie this attempt actually
            // carried; it doubles as the compare token for the
            // rotation persist. Re-snapshot each attempt: a
            // retryable response may itself rotate `REVEL_SESSION`.
            let (cookie, sent_session) = {
                let jar = self
                    .jar
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (jar.header_value(), jar.session().map(str::to_owned))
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
            let result = match &body {
                Some(bytes) => req.send_bytes(bytes),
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
            let retry_after = response
                .header("retry-after")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(|secs| Duration::from_secs(secs).min(RETRY_AFTER_MAX));
            let effective_url = response.get_url().to_owned();
            let mut headers: Vec<(String, String)> = Vec::new();
            for name in response.headers_names() {
                for value in response.all(&name) {
                    headers.push((name.clone(), value.to_owned()));
                }
            }
            // Body read gets its own total deadline on top of the
            // per-read socket timeout: a server trickling one byte
            // per interval would otherwise stay under every
            // per-operation timeout forever.
            let body = read_body(url, response.into_reader(), REQUEST_TIMEOUT)?;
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
            self.persist_if_rotated(sent_session.as_deref());
            if idempotent && RETRYABLE_STATUS.contains(&status) && attempt < MAX_RETRIES {
                attempt += 1;
                let delay = retry_after.unwrap_or(RETRY_BASE * (1 << (attempt - 1)));
                std::thread::sleep(delay);
                continue;
            }
            return Ok(parsed);
        }
    }

    /// Restores the jar's `REVEL_SESSION` to `previous` after a
    /// failed `import_session` verification, so the client keeps
    /// exactly the credential it was constructed with.
    pub(super) fn restore_session(&self, previous: Option<&str>) {
        let mut jar = self
            .jar
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match previous {
            Some(value) => jar.insert(SESSION_COOKIE, value),
            None => jar.remove(SESSION_COOKIE),
        }
    }

    /// Persists the jar when `REVEL_SESSION` rotated during a
    /// response — i.e. the jar's cookie differs from `sent`, the
    /// cookie that request actually carried. Writes are suppressed
    /// while `import_session` verifies a candidate, and the
    /// compare-and-write runs under the credentials lock only while
    /// the stored file still belongs to this client's login
    /// generation *and* still holds the cookie that was sent: a
    /// client loaded before `atc logout`/`atc login`, or a delayed
    /// response carrying an older cookie inside the same generation,
    /// can never resurrect, overwrite, or roll back newer state.
    /// Anonymous first-contact cookies never clobber storage.
    pub(super) fn persist_if_rotated(&self, sent: Option<&str>) {
        if self.verifying.load(Ordering::SeqCst) {
            return;
        }
        let session = {
            let jar = self
                .jar
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            jar.session().map(str::to_owned)
        };
        let Some(session) = session else {
            return;
        };
        // No `Set-Cookie` rotation this response → nothing to persist.
        if sent == Some(session.as_str()) {
            return;
        }
        let had_stored = self
            .base
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .had_session;
        if !(had_stored || self.auth_state() == AuthState::Authenticated) {
            return;
        }
        let generation = self
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let _ = crate::state::rotate_session(self.project(), &session, generation.as_deref(), sent);
    }
}
