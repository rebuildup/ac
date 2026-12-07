//! Scripted `AtCoder` transport for CLI-level end-to-end verification
//! (issue #28).
//!
//! [`FixtureTransport`] implements [`Transport`] from a manifest
//! directory so the real `ac` binary — CLI → IPC → daemon → gateway —
//! can be exercised without touching `atcoder.jp`. The daemon selects it
//! when `AC_ATCODER_FIXTURE_DIR` names a directory containing
//! `manifest.json`; production runs never set the variable.
//!
//! Manifest shape:
//!
//! ```json
//! {
//!   "routes": [
//!     {
//!       "method": "GET",
//!       "path": "/contests/",
//!       "query_contains": "page=1",
//!       "responses": [
//!         { "status": 200, "body_file": "contests.html" },
//!         { "status": 302, "headers": { "location": "/login" }, "body_file": "empty.html" }
//!       ]
//!     }
//!   ]
//! }
//! ```
//!
//! - `method`: `GET`, `POST`, or `ANY`.
//! - `path`: exact URL path (`/contests/abc351/tasks`).
//! - `query_contains` (optional): the request query string must contain
//!   this substring.
//! - `cookie_contains` (optional): a `Cookie` request header must
//!   contain this substring (e.g. `"REVEL_SESSION="` or a full
//!   `name=value` pair). Lets authenticated-only endpoints answer
//!   differently for anonymous requests; routes are tried in order,
//!   so list the gated route before the anonymous fallback.
//! - `responses`: consumed in order; the last entry repeats once the
//!   list is exhausted.
//! - `body_file`: file under the manifest directory; `body` may be used
//!   instead for inline content. `headers` are (name, value) pairs.
//!
//! Every request is appended to `<dir>/requests.log` (method, URL, and
//! the raw body) so POST payloads can be audited after a run.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ac_network::error::TransportError;
use ac_network::transport::{HttpRequest, HttpResponse, Transport};
use serde::Deserialize;

/// Environment variable selecting the fixture directory. Test-only;
/// never set in production.
pub const FIXTURE_DIR_ENV: &str = "AC_ATCODER_FIXTURE_DIR";

#[derive(Debug, Deserialize)]
struct Manifest {
    routes: Vec<RouteSpec>,
}

#[derive(Debug, Deserialize)]
struct RouteSpec {
    method: String,
    path: String,
    #[serde(default)]
    query_contains: Option<String>,
    #[serde(default)]
    cookie_contains: Option<String>,
    responses: Vec<CannedResponse>,
}

#[derive(Debug, Deserialize)]
struct CannedResponse {
    status: u16,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    body_file: Option<String>,
    #[serde(default)]
    body: Option<String>,
}

struct Route {
    spec: RouteSpec,
    next: usize,
}

/// Scripted transport reading canned responses from a manifest dir.
pub struct FixtureTransport {
    dir: PathBuf,
    routes: Mutex<Vec<Route>>,
    log: Mutex<std::fs::File>,
}

impl FixtureTransport {
    /// Loads `manifest.json` from `dir` and opens the request log.
    ///
    /// # Errors
    ///
    /// [`std::io::Error`] when the manifest cannot be read/parsed or the
    /// log cannot be created.
    pub fn open(dir: &Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(dir.join("manifest.json"))?;
        let manifest: Manifest = serde_json::from_str(&text).map_err(|err| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("invalid fixture manifest: {err}"),
            )
        })?;
        let routes = manifest
            .routes
            .into_iter()
            .map(|spec| Route { spec, next: 0 })
            .collect();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("requests.log"))?;
        Ok(Self {
            dir: dir.to_path_buf(),
            routes: Mutex::new(routes),
            log: Mutex::new(log),
        })
    }

    fn log_request(&self, request: &HttpRequest) {
        use std::io::Write;
        let mut log = self
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = writeln!(log, ">>> {} {}", method_name(request), request.url);
        if let Some(body) = &request.body {
            let _ = writeln!(log, "{}", String::from_utf8_lossy(body));
        }
        let _ = writeln!(log, "---");
    }
}

/// `true` when any `Cookie` request header contains `needle`. Header
/// names match case-insensitively; the value match is a plain
/// substring so a manifest can gate on a cookie name or a full
/// `name=value` pair.
fn has_cookie(request: &HttpRequest, needle: &str) -> bool {
    request
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("cookie"))
        .any(|(_, value)| value.contains(needle))
}

fn method_name(request: &HttpRequest) -> &'static str {
    match request.method {
        ac_network::Method::Get => "GET",
        ac_network::Method::Post => "POST",
    }
}

/// Splits an absolute URL into (path, query). Fixture URLs are always
/// `https://atcoder.jp/...`; anything without a path yields `/`.
fn split_url(url: &str) -> (String, String) {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path_start = rest.find('/').unwrap_or(rest.len());
    let path_query = &rest[path_start..];
    match path_query.split_once('?') {
        Some((path, query)) => (path.to_owned(), query.to_owned()),
        None => (path_query.to_owned(), String::new()),
    }
}

impl Transport for FixtureTransport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.log_request(request);
        let method = method_name(request);
        let (path, query) = split_url(&request.url);
        let mut routes = self
            .routes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let route = routes.iter_mut().find(|route| {
            let spec = &route.spec;
            let method_ok =
                spec.method.eq_ignore_ascii_case("any") || spec.method.eq_ignore_ascii_case(method);
            let query_ok = spec
                .query_contains
                .as_ref()
                .is_none_or(|needle| query.contains(needle.as_str()));
            let cookie_ok = spec
                .cookie_contains
                .as_ref()
                .is_none_or(|needle| has_cookie(request, needle));
            method_ok && spec.path == path && query_ok && cookie_ok
        });
        let Some(route) = route else {
            return Err(TransportError::Request(format!(
                "fixture miss: {method} {path}?{query}"
            )));
        };
        let index = route.next.min(route.spec.responses.len() - 1);
        route.next += 1;
        let canned = &route.spec.responses[index];
        let body = match (&canned.body_file, &canned.body) {
            (Some(file), _) => std::fs::read(self.dir.join(file)).map_err(|err| {
                TransportError::Request(format!("cannot read fixture body {file}: {err}"))
            })?,
            (None, Some(text)) => text.clone().into_bytes(),
            (None, None) => Vec::new(),
        };
        let headers = canned
            .headers
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        Ok(HttpResponse {
            status: canned.status,
            url: request.url.clone(),
            headers,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_fixture(dir: &Path) {
        std::fs::write(dir.join("manifest.json"), r#"{
            "routes": [
                {"method": "GET", "path": "/contests/", "responses": [
                    {"status": 200, "body": "list"}
                ]},
                {"method": "POST", "path": "/contests/x/submit",
                 "query_contains": "sids",
                 "responses": [
                    {"status": 302, "headers": {"location": "/contests/x/submissions/me"}, "body": ""},
                    {"status": 200, "body": "second"}
                ]}
            ]
        }"#).expect("manifest");
    }

    #[test]
    fn routes_match_method_path_and_query() {
        let tmp = tempfile::tempdir().expect("tmp");
        write_fixture(tmp.path());
        let transport = FixtureTransport::open(tmp.path()).expect("open");
        let get = HttpRequest::get("https://atcoder.jp/contests/");
        let resp = transport.send(&get).expect("get");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.text(), "list");

        let post = HttpRequest::post_form(
            "https://atcoder.jp/contests/x/submit?sids[]=1",
            b"a=b".to_vec(),
        );
        let first = transport.send(&post).expect("post1");
        assert_eq!(first.status, 302);
        assert_eq!(first.location(), Some("/contests/x/submissions/me"));
        // Second call consumes the next canned response.
        let second = transport.send(&post).expect("post2");
        assert_eq!(second.status, 200);
        // Exhausted: the last response repeats.
        let third = transport.send(&post).expect("post3");
        assert_eq!(third.status, 200);

        let miss = HttpRequest::get("https://atcoder.jp/other");
        assert!(transport.send(&miss).is_err());
    }

    #[test]
    fn cookie_contains_gates_route_selection() {
        let tmp = tempfile::tempdir().expect("tmp");
        std::fs::write(
            tmp.path().join("manifest.json"),
            r#"{
                "routes": [
                    {"method": "GET", "path": "/settings",
                     "cookie_contains": "REVEL_SESSION=good",
                     "responses": [{"status": 200, "body": "in"}]},
                    {"method": "GET", "path": "/settings",
                     "responses": [
                         {"status": 302, "headers": {"location": "/login"}, "body": ""}
                     ]}
                ]
            }"#,
        )
        .expect("manifest");
        let transport = FixtureTransport::open(tmp.path()).expect("open");

        let mut authed = HttpRequest::get("https://atcoder.jp/settings");
        authed
            .headers
            .push(("cookie".to_owned(), "REVEL_SESSION=good".to_owned()));
        assert_eq!(transport.send(&authed).expect("authed").status, 200);

        // No cookie and a wrong value both fall through to the
        // anonymous route; the gated route's response is not consumed.
        let anon = HttpRequest::get("https://atcoder.jp/settings");
        let resp = transport.send(&anon).expect("anon");
        assert_eq!(resp.status, 302);
        assert_eq!(resp.location(), Some("/login"));

        let mut bad = HttpRequest::get("https://atcoder.jp/settings");
        bad.headers
            .push(("cookie".to_owned(), "REVEL_SESSION=bad".to_owned()));
        assert_eq!(transport.send(&bad).expect("bad").status, 302);
    }

    #[test]
    fn request_log_records_bodies() {
        let tmp = tempfile::tempdir().expect("tmp");
        write_fixture(tmp.path());
        let transport = FixtureTransport::open(tmp.path()).expect("open");
        let post = HttpRequest::post_form(
            "https://atcoder.jp/contests/x/submit?sids[]=1",
            b"k=v".to_vec(),
        );
        transport.send(&post).expect("post");
        let log = std::fs::read_to_string(tmp.path().join("requests.log")).expect("log");
        assert!(log.contains("POST https://atcoder.jp/contests/x/submit"));
        assert!(log.contains("k=v"));
    }
}
