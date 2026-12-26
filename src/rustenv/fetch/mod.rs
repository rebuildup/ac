//! Bounded HTTPS fetch for official `AtCoder` environment sources.
//!
//! Every request stays on an explicit host allowlist across manual
//! redirects (no blind `ureq` redirect following), caps the body
//! size, and shares the deadline-bounded DNS resolver. Only
//! *declaration* data is fetched — the official install script is
//! parsed as text and never executed.

use std::time::Duration;

use crate::error::{AppError, Result};
use crate::http::{USER_AGENT, read_body, resolver};

/// Hosts official environment documents may live on. `atcoder.jp`
/// pages link into `img.atcoder.jp` for files and the lock lives on
/// `raw.githubusercontent.com`.
const ALLOWED_HOSTS: &[&str] = &[
    "atcoder.jp",
    "img.atcoder.jp",
    "raw.githubusercontent.com",
    "github.com",
    "codeload.github.com",
];

/// Per-request cap; trickling bodies are additionally bounded by
/// [`read_body`]'s total deadline.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Total redirect hops followed manually.
const MAX_REDIRECTS: usize = 5;
/// Hard cap on any single fetched document.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Injectable fetch surface so sync/discovery stay unit-testable
/// without network.
pub trait Fetch {
    /// `GET url` → body bytes. Implementations own redirect policy,
    /// size caps, and timeouts.
    ///
    /// # Errors
    ///
    /// Transport/validation failures described by the implementation.
    fn get(&self, url: &str) -> Result<Vec<u8>>;
}

/// Production [`Fetch`]: manual redirect loop over an allowlisted
/// https origin set.
#[derive(Clone, Copy, Debug, Default)]
pub struct HttpFetch;

impl Fetch for HttpFetch {
    fn get(&self, url: &str) -> Result<Vec<u8>> {
        let mut current = url.to_owned();
        for _ in 0..=MAX_REDIRECTS {
            check_url(&current)?;
            let agent = ureq::AgentBuilder::new()
                .redirects(0)
                .timeout(REQUEST_TIMEOUT)
                .timeout_read(REQUEST_TIMEOUT)
                .timeout_write(REQUEST_TIMEOUT)
                .resolver(resolver::TimeoutResolver)
                .user_agent(USER_AGENT)
                .build();
            let response = agent
                .get(&current)
                .call()
                .map_err(|e| AppError::env(format!("GET {current} failed: {e}")))?;
            let status = response.status();
            if (300..400).contains(&status) {
                let location = response
                    .header("location")
                    .ok_or_else(|| env_err(format!("GET {current}: redirect without Location")))?;
                current = resolve_redirect(&current, location)?;
                continue;
            }
            if status != 200 {
                return Err(env_err(format!("GET {current} returned http {status}")));
            }
            if let Some(len) = response.header("content-length") {
                if len.parse::<usize>().is_ok_and(|n| n > MAX_BODY_BYTES) {
                    return Err(env_err(format!(
                        "GET {current}: body exceeds {MAX_BODY_BYTES} bytes"
                    )));
                }
            }
            let body = read_body(&current, response.into_reader(), REQUEST_TIMEOUT)?;
            if body.len() > MAX_BODY_BYTES {
                return Err(env_err(format!(
                    "GET {current}: body exceeds {MAX_BODY_BYTES} bytes"
                )));
            }
            return Ok(body);
        }
        Err(env_err(format!(
            "GET {url}: exceeded {MAX_REDIRECTS} redirects"
        )))
    }
}

fn env_err(msg: impl Into<String>) -> AppError {
    AppError::env(msg.into())
}

/// Scheme + host allowlist gate applied to every request *and* every
/// redirect target before it is fetched.
fn check_url(url: &str) -> Result<()> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| env_err(format!("refusing non-https URL: {url}")))?;
    let host = rest.split('/').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    if !ALLOWED_HOSTS.contains(&host) {
        return Err(env_err(format!(
            "refusing official fetch from disallowed host `{host}`"
        )));
    }
    Ok(())
}

/// Resolves a `Location` header against the request URL. Absolute
/// https URLs pass through; root-relative paths resolve against the
/// request origin; anything else is refused.
fn resolve_redirect(base: &str, location: &str) -> Result<String> {
    if location.starts_with("https://") {
        return Ok(location.to_owned());
    }
    if location.starts_with("//") {
        return Err(env_err(format!(
            "refusing protocol-relative redirect `{location}` from {base}"
        )));
    }
    if location.starts_with('/') {
        let origin = base
            .strip_prefix("https://")
            .and_then(|r| r.split('/').next())
            .map(|h| format!("https://{h}"))
            .ok_or_else(|| env_err(format!("cannot resolve redirect {location}")))?;
        return Ok(format!("{origin}{location}"));
    }
    Err(env_err(format!(
        "unsupported redirect target `{location}` from {base}"
    )))
}

#[cfg(test)]
mod tests;
