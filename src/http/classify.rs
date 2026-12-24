//! Response classification: Cloudflare challenge shells and
//! `/login` redirects.

use crate::error::{AppError, Result};

use super::{AuthState, Response};

/// Largest body treated as a widget-only challenge shell.
const CHALLENGE_SHELL_MAX_BYTES: usize = 8 * 1024;

/// `true` when the body is a Cloudflare interstitial/challenge page.
/// Embedded Turnstile widgets inside real pages are benign.
#[must_use]
pub fn is_challenge_page(body: &[u8]) -> bool {
    const INTERSTITIAL: &[&str] = &[
        "just a moment",
        "checking your browser",
        "attention required",
        "window._cf_chl_opt",
        "__cf_chl",
        "cf-chl-",
    ];
    const WIDGET: &[&str] = &["cf-challenge", "challenges.cloudflare.com", "cf-turnstile"];
    let text = String::from_utf8_lossy(body).to_lowercase();
    if INTERSTITIAL.iter().any(|m| text.contains(m)) {
        return true;
    }
    body.len() < CHALLENGE_SHELL_MAX_BYTES && WIDGET.iter().any(|m| text.contains(m))
}

/// `true` when the response redirects to `/login`.
#[must_use]
pub fn is_login_redirect(response: &Response) -> bool {
    response.location().is_some_and(is_login_location) || is_login_location(&response.url)
}

fn is_login_location(target: &str) -> bool {
    let path = match target.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map_or("", |(_, p)| p),
        None => target.strip_prefix('/').unwrap_or(target),
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    path == "login" || path.starts_with("login/")
}

/// Classifies `GET /settings` for session liveness.
pub(crate) fn classify_liveness(response: &Response) -> Result<AuthState> {
    if is_challenge_page(&response.body) {
        return Err(AppError::env(
            "AtCoder served a browser challenge; complete sign-in in your browser and retry",
        ));
    }
    if response.status == 200 {
        return Ok(AuthState::Authenticated);
    }
    if is_login_redirect(response) {
        return Ok(AuthState::Anonymous);
    }
    Err(AppError::env(format!(
        "unexpected /settings response (http {})",
        response.status
    )))
}

/// Post-request guard: challenge pages and expired sessions.
pub(crate) fn classify_response(response: &Response) -> Result<()> {
    if is_challenge_page(&response.body) {
        return Err(AppError::env(
            "AtCoder served a browser challenge; complete sign-in in your browser and retry",
        ));
    }
    if is_login_redirect(response) {
        return Err(AppError::usage(
            "AtCoder session expired; run `atc login` again",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenge_detection_ignores_embedded_widget() {
        let page = format!(
            "<html><body>{}<div class=\"cf-challenge\"></div></body></html>",
            "x".repeat(9000)
        );
        assert!(!is_challenge_page(page.as_bytes()));
        assert!(is_challenge_page(
            b"<html><title>Just a moment...</title>window._cf_chl_opt={}</html>"
        ));
    }

    #[test]
    fn login_redirect_detection() {
        let resp = Response {
            status: 302,
            url: "https://atcoder.jp/settings".to_owned(),
            headers: vec![("location".to_owned(), "/login?x=1".to_owned())],
            body: vec![],
        };
        assert!(is_login_redirect(&resp));
    }
}
