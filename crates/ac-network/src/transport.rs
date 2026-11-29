//! HTTP transport seam.
//!
//! [`Transport`] is the only way the session layer reaches the network, so
//! tests substitute a mock and the production path uses
//! [`ReqwestTransport`]. Requests and responses are plain data; the
//! transport knows nothing about cookies, auth, or caching.

use crate::error::TransportError;

/// HTTP method supported by the transport seam. `POST` exists for the
/// submission pipeline (issue #21); this layer never issues it itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// `GET`.
    Get,
    /// `POST` with an `application/x-www-form-urlencoded` body.
    Post,
}

/// One outbound HTTP request.
#[derive(Clone, Debug)]
pub struct HttpRequest {
    /// HTTP method.
    pub method: Method,
    /// Absolute URL.
    pub url: String,
    /// Extra headers (name, value). The session layer adds `Cookie` and
    /// `User-Agent`; transports may add their own.
    pub headers: Vec<(String, String)>,
    /// Request body; `POST` sends it as
    /// `application/x-www-form-urlencoded`.
    pub body: Option<Vec<u8>>,
    /// Whether to follow redirects. Auth checks need `false` to observe
    /// the raw 302 → `/login` signal.
    pub follow_redirects: bool,
}

impl HttpRequest {
    /// Builds a `GET` request.
    #[must_use]
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: Method::Get,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            follow_redirects: true,
        }
    }

    /// Builds a `POST` request with a form body.
    #[must_use]
    pub fn post_form(url: impl Into<String>, body: Vec<u8>) -> Self {
        Self {
            method: Method::Post,
            url: url.into(),
            headers: vec![(
                "content-type".to_owned(),
                "application/x-www-form-urlencoded".to_owned(),
            )],
            body: Some(body),
            follow_redirects: false,
        }
    }
}

/// One inbound HTTP response.
///
/// `headers` keeps the names as received; lookups go through
/// [`HttpResponse::header`] which is case-insensitive. `url` is the
/// effective URL — after redirects when they were followed.
#[derive(Clone, Debug)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// Effective request URL.
    pub url: String,
    /// Response headers as (name, value) pairs.
    pub headers: Vec<(String, String)>,
    /// Raw response body.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Returns the first header value matching `name`, case-insensitively.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// All `Set-Cookie` header values, in order.
    pub fn set_cookies(&self) -> impl Iterator<Item = &str> {
        self.headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, value)| value.as_str())
    }

    /// `Location` header of a redirect response.
    #[must_use]
    pub fn location(&self) -> Option<&str> {
        self.header("location")
    }

    /// `true` for 3xx statuses.
    #[must_use]
    pub fn is_redirect(&self) -> bool {
        (300..400).contains(&self.status)
    }

    /// Body decoded as UTF-8 with replacement; `AtCoder` pages are UTF-8.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Pluggable HTTP transport.
///
/// Implementations must not log or surface header values (cookie secrets)
/// in errors.
pub trait Transport: Send + Sync {
    /// Sends `request` and returns the response.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError`] when the request cannot be completed.
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError>;
}

/// Production transport backed by `reqwest` (blocking, rustls).
pub struct ReqwestTransport {
    follow: reqwest::blocking::Client,
    no_follow: reqwest::blocking::Client,
}

impl ReqwestTransport {
    /// Total request deadline.
    pub const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

    /// Builds a transport with the product `User-Agent`.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Request`] when the HTTP client cannot be
    /// constructed.
    pub fn new() -> Result<Self, TransportError> {
        Self::with_user_agent(crate::USER_AGENT)
    }

    /// Builds a transport with an explicit `User-Agent` (tests, tooling).
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::Request`] when the HTTP client cannot be
    /// constructed.
    pub fn with_user_agent(user_agent: &str) -> Result<Self, TransportError> {
        let build = |follow: reqwest::redirect::Policy| {
            reqwest::blocking::Client::builder()
                .user_agent(user_agent)
                .timeout(Self::TIMEOUT)
                .redirect(follow)
                .build()
        };
        let follow = build(reqwest::redirect::Policy::limited(10))
            .map_err(|err| TransportError::Request(err.to_string()))?;
        let no_follow = build(reqwest::redirect::Policy::none())
            .map_err(|err| TransportError::Request(err.to_string()))?;
        Ok(Self { follow, no_follow })
    }
}

impl Transport for ReqwestTransport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let client = if request.follow_redirects {
            &self.follow
        } else {
            &self.no_follow
        };
        let mut builder = client.request(
            match request.method {
                Method::Get => reqwest::Method::GET,
                Method::Post => reqwest::Method::POST,
            },
            &request.url,
        );
        for (name, value) in &request.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        if let Some(body) = &request.body {
            builder = builder.body(body.clone());
        }
        let response = builder.send().map_err(|err| {
            if err.is_timeout() {
                TransportError::Timeout
            } else if err.is_connect() {
                TransportError::Connect(err.without_url().to_string())
            } else {
                // reqwest error text contains the URL but never header
                // values; URLs carry no credentials here.
                TransportError::Request(err.without_url().to_string())
            }
        })?;
        let status = response.status().as_u16();
        let url = response.url().to_string();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_owned(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                )
            })
            .collect();
        let body = response
            .bytes()
            .map_err(|err| TransportError::Request(err.without_url().to_string()))?
            .to_vec();
        Ok(HttpResponse {
            status,
            url,
            headers,
            body,
        })
    }
}
