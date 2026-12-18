//! Dropbox shared-link access for system testcases (issue #100).
//!
//! `AtCoder` publishes some contests' system testcases through public
//! Dropbox shared links. Downloading them requires the *user's own*
//! Dropbox API token (`files.metadata.read` + `sharing.read` scopes),
//! stored at `<data dir>/tokens/dropbox.json` (mode 0600) — the same
//! layout cargo-compete uses. Token values are never logged or emitted;
//! [`DropboxToken`]'s `Debug` impl is redacted and no error path carries
//! the token or the `Authorization` header.
//!
//! Only the official Dropbox API is used: `sharing/get_shared_link_metadata`,
//! `files/list_folder`(+`continue`), and `sharing/get_shared_link_file`.
//! There is no HTML scraping of dropbox.com and no attempt to reach
//! access-restricted content — links that are not public simply fail.

use std::fmt;
use std::path::{Path, PathBuf};

use ac_network::transport::{HttpRequest, Method, Transport};
use serde::Deserialize;
use serde_json::{Value, json};

/// `api.dropboxapi.com` RPC endpoint base.
const API_BASE: &str = "https://api.dropboxapi.com/2";
/// `content.dropboxapi.com` endpoint base (file bytes).
const CONTENT_BASE: &str = "https://content.dropboxapi.com/2";

/// The community share `cargo-compete`/`snowchains` resolves
/// `retrieve testcases --full` against. Kept as the fallback index for
/// contests without a statement-embedded link.
pub const COMMUNITY_SHARE_URL: &str =
    "https://www.dropbox.com/sh/arnpe0ef5wds8cv/AAAk_SECQ2Nc6SVGii3rHX6Fa?dl=0";

/// Where the user's Dropbox API token lives, relative to the data dir:
/// `<data dir>/tokens/dropbox.json`.
#[must_use]
pub fn token_path(data_dir: &Path) -> PathBuf {
    data_dir.join("tokens").join("dropbox.json")
}

/// Guidance appended to "no token" errors so the user can fix it.
#[must_use]
pub fn setup_guidance(path: &Path) -> String {
    format!(
        "create a Dropbox app token with `files.metadata.read` and `sharing.read` scopes \
         and save {{\"access_token\": \"...\"}} to {} (chmod 600)",
        path.display()
    )
}

/// A Dropbox API access token. The value is only ever placed in the
/// `Authorization` header; `Debug` and `Display` are redacted.
#[derive(Clone)]
pub struct DropboxToken {
    access_token: String,
}

impl DropboxToken {
    /// Wraps a raw token value (tests, loaders).
    #[must_use]
    pub fn new(access_token: impl Into<String>) -> Self {
        Self {
            access_token: access_token.into(),
        }
    }
}

impl fmt::Debug for DropboxToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DropboxToken(<redacted>)")
    }
}

/// Errors from loading the token file. Messages carry paths and parse
/// reasons only — never token material.
#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    /// No token file exists at the expected path.
    #[error("dropbox token not found at {0}")]
    Missing(PathBuf),
    /// The file exists but cannot be read.
    #[error("cannot read dropbox token {path}: {source}")]
    Io {
        /// Token file path.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// The file is not a `{"access_token": "..."}` JSON document.
    #[error("dropbox token {path} is malformed: {reason}")]
    Malformed {
        /// Token file path.
        path: PathBuf,
        /// What was wrong with the contents.
        reason: String,
    },
}

#[derive(Deserialize)]
struct TokenFile {
    access_token: String,
}

/// Loads `<data dir>/tokens/dropbox.json` (`{"access_token": "..."}`).
///
/// # Errors
///
/// [`TokenError::Missing`] when the file does not exist,
/// [`TokenError::Io`] on read failure, [`TokenError::Malformed`] when
/// the JSON lacks a non-empty `access_token`.
pub fn load_token(path: &Path) -> Result<DropboxToken, TokenError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(TokenError::Missing(path.to_path_buf()));
        }
        Err(source) => {
            return Err(TokenError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let file: TokenFile = serde_json::from_str(&text).map_err(|err| TokenError::Malformed {
        path: path.to_path_buf(),
        reason: format!("invalid JSON ({err})"),
    })?;
    if file.access_token.trim().is_empty() {
        return Err(TokenError::Malformed {
            path: path.to_path_buf(),
            reason: "`access_token` is empty".to_owned(),
        });
    }
    Ok(DropboxToken::new(file.access_token))
}

/// A validated public Dropbox shared link (`dropbox.com/sh/…` or
/// `/s/…`). Construct only via [`parse_shared_link`] so non-Dropbox or
/// malformed inputs are rejected up front.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedLink {
    /// Canonical `https://` URL sent to the API (http upgraded, fragment
    /// dropped, query preserved).
    pub url: String,
}

/// Parses and validates a user-supplied shared link.
///
/// Accepts `http(s)://(www.)dropbox.com/sh/<id>/<key>` and `/s/…` URLs —
/// the shapes `dl=0` share links take. Anything else (other hosts,
/// non-share paths, missing parts) is rejected: the CLI must never
/// guess alternate sources.
///
/// # Errors
///
/// Returns a human-readable reason when `input` is not a Dropbox shared
/// link.
pub fn parse_shared_link(input: &str) -> Result<SharedLink, String> {
    let input = input.trim();
    let (scheme, rest) = input
        .split_once("://")
        .ok_or_else(|| "not a URL (expected https://www.dropbox.com/sh/… or /s/…)".to_owned())?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(format!("unsupported URL scheme `{scheme}`"));
    }
    // Drop any fragment; keep the query (`dl=0` etc. is harmless).
    let rest = rest.split('#').next().unwrap_or(rest);
    let (authority, path_query) = rest
        .split_once('/')
        .map(|(a, p)| (a, format!("/{p}")))
        .unwrap_or((rest, String::new()));
    let host = authority.split(['?', ':']).next().unwrap_or(authority);
    if !host.eq_ignore_ascii_case("dropbox.com") && !host.eq_ignore_ascii_case("www.dropbox.com") {
        return Err(format!("host `{host}` is not dropbox.com"));
    }
    let path = path_query.split('?').next().unwrap_or("");
    if !(path.starts_with("/sh/") || path.starts_with("/s/")) {
        return Err("not a Dropbox shared link (expected a /sh/… or /s/… URL)".to_owned());
    }
    if path == "/sh/" || path == "/s/" {
        return Err("shared link is missing its id/key".to_owned());
    }
    let query = path_query
        .split_once('?')
        .map(|(_, q)| format!("?{q}"))
        .unwrap_or_default();
    Ok(SharedLink {
        url: format!("https://{host}{path}{query}"),
    })
}

/// What a shared link points at, from `sharing/get_shared_link_metadata`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkKind {
    /// A single file — download it directly.
    File,
    /// A folder — list and download its contents.
    Folder,
}

/// Metadata resolved for a shared link.
#[derive(Clone, Debug)]
pub struct LinkInfo {
    /// Whether the link targets a file or a folder.
    pub kind: LinkKind,
    /// Dropbox file/folder id (`id:…`), usable as an API path.
    pub id: String,
    /// Display name.
    pub name: String,
}

/// One file inside a shared folder, ready to download.
#[derive(Clone, Debug)]
pub struct RemoteFile {
    /// API path argument for `get_shared_link_file` (the path form the
    /// listing returned or the join of parent path + name).
    pub path: String,
    /// `/`-separated path relative to the requested root (`""` = root).
    pub rel: String,
}

/// Failures from the Dropbox API. Variants carry status and Dropbox's
/// own `error_summary` text — never request headers or the token.
#[derive(Debug, thiserror::Error)]
pub enum DropboxError {
    /// Transport-level failure (DNS, TLS, timeout).
    #[error("dropbox request failed: {0}")]
    Transport(#[from] ac_network::error::TransportError),
    /// Non-200 API response.
    #[error("dropbox api error (HTTP {status}): {summary}")]
    Api {
        /// HTTP status code.
        status: u16,
        /// Dropbox `error_summary` or raw body excerpt.
        summary: String,
    },
    /// The requested path does not exist in the shared folder — the
    /// normal "this problem has no published cases" signal.
    #[error("path not found in shared link")]
    NotFound,
    /// Token rejected or lacks the required scopes (401/403).
    #[error(
        "dropbox rejected the token (HTTP {status}); check the token and its `files.metadata.read`/`sharing.read` scopes"
    )]
    Unauthorized {
        /// HTTP status code (401 or 403).
        status: u16,
    },
    /// Response body was not the expected JSON shape.
    #[error("unexpected dropbox response: {0}")]
    Parse(String),
}

/// The Dropbox shared-link API surface used by `problem system-cases`.
/// Object-safe so tests substitute a fake; production uses
/// [`DropboxClient`].
pub trait DropboxApi: Send + Sync {
    /// `sharing/get_shared_link_metadata` for `link`.
    ///
    /// # Errors
    ///
    /// [`DropboxError`] on transport, auth, or API failure.
    fn link_info(&self, link: &SharedLink) -> Result<LinkInfo, DropboxError>;

    /// Recursively lists every file under `path` inside `link`'s shared
    /// folder. `path` is `""` for the link root or a `/`-separated path
    /// relative to it (leading `/` tolerated).
    ///
    /// # Errors
    ///
    /// [`DropboxError::NotFound`] when `path` does not exist;
    /// [`DropboxError`] otherwise.
    fn list_files(&self, link: &SharedLink, path: &str) -> Result<Vec<RemoteFile>, DropboxError>;

    /// Downloads one file. `path` is the API path form — for files in a
    /// shared folder the listing's path; for file links the file id.
    ///
    /// # Errors
    ///
    /// [`DropboxError`] on transport, auth, or API failure.
    fn download(&self, link: &SharedLink, path: &str) -> Result<Vec<u8>, DropboxError>;
}

/// Production [`DropboxApi`] over any [`Transport`] (reqwest in
/// production, scripted fakes in tests).
pub struct DropboxClient<T> {
    transport: T,
    token: DropboxToken,
}

impl<T: Transport> DropboxClient<T> {
    /// Builds a client for `token` over `transport`.
    #[must_use]
    pub fn new(transport: T, token: DropboxToken) -> Self {
        Self { transport, token }
    }

    /// POSTs a JSON-RPC body to `api.dropboxapi.com` with bearer auth.
    fn rpc(&self, route: &str, body: &Value) -> Result<Value, DropboxError> {
        let request = HttpRequest {
            method: Method::Post,
            url: format!("{API_BASE}/{route}"),
            headers: vec![
                (
                    "authorization".to_owned(),
                    format!("Bearer {}", self.token.access_token),
                ),
                ("content-type".to_owned(), "application/json".to_owned()),
            ],
            body: Some(serde_json::to_vec(body).unwrap_or_default()),
            follow_redirects: true,
        };
        let response = self.transport.send(&request)?;
        check_status(&response)?;
        serde_json::from_slice(&response.body)
            .map_err(|err| DropboxError::Parse(format!("{route}: {err}")))
    }

    /// POSTs to `content.dropboxapi.com` with the `Dropbox-API-Arg`
    /// header carrying `{"url", "path"}`; returns raw bytes.
    fn content(&self, route: &str, link: &SharedLink, path: &str) -> Result<Vec<u8>, DropboxError> {
        let arg = json!({ "url": link.url, "path": path }).to_string();
        let request = HttpRequest {
            method: Method::Post,
            url: format!("{CONTENT_BASE}/{route}"),
            headers: vec![
                (
                    "authorization".to_owned(),
                    format!("Bearer {}", self.token.access_token),
                ),
                ("dropbox-api-arg".to_owned(), arg),
            ],
            body: None,
            follow_redirects: true,
        };
        let response = self.transport.send(&request)?;
        check_status(&response)?;
        Ok(response.body)
    }

    /// One `files/list_folder` page for `path` (non-recursive).
    fn list_page(
        &self,
        link: &SharedLink,
        path: &str,
    ) -> Result<(Vec<ListEntry>, String, bool), DropboxError> {
        let body = json!({
            "shared_link": { "url": link.url },
            "path": path,
        });
        let value = self.rpc("files/list_folder", &body)?;
        parse_list_page(&value)
    }

    /// `files/list_folder/continue` for a cursor.
    fn list_continue(&self, cursor: &str) -> Result<(Vec<ListEntry>, String, bool), DropboxError> {
        let body = json!({ "cursor": cursor });
        let value = self.rpc("files/list_folder/continue", &body)?;
        parse_list_page(&value)
    }
}

/// Entry tag inside a `files/list_folder` result.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = ".tag", rename_all = "snake_case")]
enum ListEntry {
    /// A file; `path_display` is the canonical path when present.
    File {
        /// Entry name (last path component).
        name: String,
        /// Canonical path reported by the API, when included.
        #[serde(default)]
        path_display: Option<String>,
    },
    /// A folder.
    Folder {
        /// Entry name.
        name: String,
        /// Canonical path reported by the API, when included.
        #[serde(default)]
        path_display: Option<String>,
    },
    /// A deleted entry — listings of live folders rarely include these;
    /// skipped like snowchains does implicitly by bailing, but we simply
    /// ignore them.
    Deleted {
        /// Entry name.
        #[allow(dead_code)]
        name: String,
    },
}

fn parse_list_page(value: &Value) -> Result<(Vec<ListEntry>, String, bool), DropboxError> {
    let entries = serde_json::from_value::<Vec<ListEntry>>(
        value.get("entries").cloned().unwrap_or_else(|| json!([])),
    )
    .map_err(|err| DropboxError::Parse(format!("list_folder entries: {err}")))?;
    let cursor = value
        .get("cursor")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let has_more = value
        .get("has_more")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok((entries, cursor, has_more))
}

/// Maps an HTTP response to `Ok(())` or a typed [`DropboxError`].
/// 401/403 mean the token is unusable; 409 with `.error[".tag"] ==
/// "path"` is the routine "no such folder" answer.
fn check_status(response: &ac_network::transport::HttpResponse) -> Result<(), DropboxError> {
    if response.status == 200 {
        return Ok(());
    }
    if response.status == 401 || response.status == 403 {
        return Err(DropboxError::Unauthorized {
            status: response.status,
        });
    }
    let body = response.text();
    let parsed = serde_json::from_str::<Value>(&body).ok();
    let summary = parsed
        .as_ref()
        .and_then(|v| v.get("error_summary"))
        .and_then(Value::as_str)
        .map_or_else(
            // Keep a bounded excerpt; error bodies never contain secrets.
            || body.chars().take(200).collect(),
            str::to_owned,
        );
    let is_path_not_found = parsed
        .as_ref()
        .and_then(|v| v.pointer("/error/.tag"))
        .and_then(Value::as_str)
        == Some("path");
    if response.status == 409 && is_path_not_found {
        return Err(DropboxError::NotFound);
    }
    Err(DropboxError::Api {
        status: response.status,
        summary,
    })
}

impl<T: Transport> DropboxApi for DropboxClient<T> {
    fn link_info(&self, link: &SharedLink) -> Result<LinkInfo, DropboxError> {
        let value = self.rpc(
            "sharing/get_shared_link_metadata",
            &json!({ "url": link.url }),
        )?;
        let kind = match value.get(".tag").and_then(Value::as_str) {
            Some("file") => LinkKind::File,
            Some("folder") => LinkKind::Folder,
            other => {
                return Err(DropboxError::Parse(format!(
                    "shared link metadata tag {other:?}"
                )));
            }
        };
        Ok(LinkInfo {
            kind,
            id: value
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            name: value
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
    }

    fn list_files(&self, link: &SharedLink, path: &str) -> Result<Vec<RemoteFile>, DropboxError> {
        let root = normalize_root(path);
        let mut files = Vec::new();
        // Breadth-first walk so `rel` paths stay relative to `root`.
        let mut pending = vec![root.clone()];
        while let Some(dir) = pending.pop() {
            let (mut entries, mut cursor, mut has_more) = self.list_page(link, &dir)?;
            loop {
                for entry in &entries {
                    let (name, entry_path, is_folder) = match entry {
                        ListEntry::File { name, path_display } => {
                            (name, path_display.clone(), false)
                        }
                        ListEntry::Folder { name, path_display } => {
                            (name, path_display.clone(), true)
                        }
                        ListEntry::Deleted { .. } => continue,
                    };
                    // The API's own path form round-trips into the
                    // download call; fall back to joining when absent.
                    let api_path = entry_path.unwrap_or_else(|| join_path(&dir, name));
                    if is_folder {
                        // `etc` holds non-testcase metadata in the
                        // community share (same exclusion as snowchains).
                        if name != "etc" {
                            pending.push(api_path.clone());
                        }
                    } else {
                        let rel = api_path.strip_prefix(&root).map_or_else(
                            || api_path.clone(),
                            |rest| rest.trim_start_matches('/').to_owned(),
                        );
                        files.push(RemoteFile {
                            path: api_path,
                            rel,
                        });
                    }
                }
                if !has_more {
                    break;
                }
                let page = self.list_continue(&cursor)?;
                entries = page.0;
                cursor = page.1;
                has_more = page.2;
            }
        }
        files.sort_by(|a, b| a.rel.cmp(&b.rel));
        Ok(files)
    }

    fn download(&self, link: &SharedLink, path: &str) -> Result<Vec<u8>, DropboxError> {
        self.content("sharing/get_shared_link_file", link, path)
    }
}

/// Normalizes a user/API path to the `/`-rooted, no-trailing-slash form
/// the community share uses (`""` stays `""`).
fn normalize_root(path: &str) -> String {
    let trimmed = path.trim().trim_start_matches('/').trim_end_matches('/');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("/{trimmed}")
    }
}

/// Joins a parent API path and an entry name the way the reference
/// implementation does.
fn join_path(parent: &str, name: &str) -> String {
    format!("{}/{}", parent.trim_end_matches('/'), name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_network::transport::HttpResponse;

    #[test]
    fn token_roundtrip_and_redaction() {
        let tmp = tempfile::tempdir().expect("tmp");
        let path = token_path(tmp.path());
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, r#"{"access_token": "tok-123"}"#).expect("write");
        let token = load_token(&path).expect("load");
        assert_eq!(format!("{token:?}"), "DropboxToken(<redacted>)");
        assert!(!format!("{token:?}").contains("tok-123"));
    }

    #[test]
    fn token_missing_and_malformed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let path = token_path(tmp.path());
        assert!(matches!(load_token(&path), Err(TokenError::Missing(_))));
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, "{not json").expect("write");
        assert!(matches!(
            load_token(&path),
            Err(TokenError::Malformed { .. })
        ));
        std::fs::write(&path, r#"{"access_token": "  "}"#).expect("write");
        assert!(matches!(
            load_token(&path),
            Err(TokenError::Malformed { .. })
        ));
    }

    #[test]
    fn shared_link_parsing() {
        let link = parse_shared_link(
            "https://www.dropbox.com/sh/arnpe0ef5wds8cv/AAAk_SECQ2Nc6SVGii3rHX6Fa?dl=0",
        )
        .expect("folder link");
        assert_eq!(
            link.url,
            "https://www.dropbox.com/sh/arnpe0ef5wds8cv/AAAk_SECQ2Nc6SVGii3rHX6Fa?dl=0"
        );
        let file = parse_shared_link("http://dropbox.com/s/abc123/key/file.txt?dl=0#frag")
            .expect("file link");
        assert_eq!(file.url, "https://dropbox.com/s/abc123/key/file.txt?dl=0");
        for bad in [
            "not a url",
            "https://example.com/sh/a/b",
            "https://www.dropbox.com/home",
            "ftp://www.dropbox.com/sh/a/b",
        ] {
            assert!(parse_shared_link(bad).is_err(), "{bad} must fail");
        }
    }

    /// Scripted transport: routes on URL prefix + JSON `path` field in
    /// the request body (or `Dropbox-API-Arg` path for downloads).
    struct FakeTransport {
        /// (url-substring, path-substring-or-None, response) rules.
        rules: Vec<(String, Option<String>, HttpResponse)>,
        requests: std::sync::Mutex<Vec<HttpRequest>>,
    }

    impl FakeTransport {
        fn new(rules: Vec<(String, Option<String>, HttpResponse)>) -> Self {
            Self {
                rules,
                requests: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn request_paths(&self) -> Vec<String> {
            self.requests
                .lock()
                .expect("requests")
                .iter()
                .map(|req| {
                    req.body
                        .as_ref()
                        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                        .and_then(|v| {
                            v.get("path")
                                .or_else(|| v.pointer("/shared_link/path"))
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        })
                        .or_else(|| {
                            req.headers
                                .iter()
                                .find(|(k, _)| k.eq_ignore_ascii_case("dropbox-api-arg"))
                                .and_then(|(_, v)| serde_json::from_str::<Value>(v).ok())
                                .and_then(|v| {
                                    v.get("path").and_then(Value::as_str).map(str::to_owned)
                                })
                        })
                        .unwrap_or_default()
                })
                .collect()
        }
    }

    impl Transport for FakeTransport {
        fn send(
            &self,
            request: &HttpRequest,
        ) -> Result<HttpResponse, ac_network::error::TransportError> {
            self.requests
                .lock()
                .expect("requests")
                .push(request.clone());
            for (url_part, path_part, response) in &self.rules {
                if !request.url.contains(url_part.as_str()) {
                    continue;
                }
                if let Some(want) = path_part {
                    let got = request
                        .body
                        .as_ref()
                        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                        .and_then(|v| v.get("path").and_then(Value::as_str).map(str::to_owned));
                    if got.as_deref() != Some(want.as_str()) {
                        continue;
                    }
                }
                return Ok(response.clone());
            }
            Ok(HttpResponse {
                status: 500,
                url: request.url.clone(),
                headers: vec![],
                body: br#"{"error_summary":"no rule matched"}"#.to_vec(),
            })
        }
    }

    fn json_response(body: &Value) -> HttpResponse {
        HttpResponse {
            status: 200,
            url: String::new(),
            headers: vec![],
            body: serde_json::to_vec(body).expect("json"),
        }
    }

    fn test_link() -> SharedLink {
        parse_shared_link(COMMUNITY_SHARE_URL).expect("community link")
    }

    #[test]
    fn list_files_walks_tree_skips_etc_and_sorts() {
        let transport = FakeTransport::new(vec![
            (
                "files/list_folder".to_owned(),
                Some("/abc351/a".to_owned()),
                json_response(&json!({
                    "entries": [
                        {".tag": "folder", "name": "in"},
                        {".tag": "folder", "name": "etc"},
                        {".tag": "file", "name": "loose.in"},
                    ],
                    "cursor": "c1",
                    "has_more": false,
                })),
            ),
            (
                "files/list_folder".to_owned(),
                Some("/abc351/a/in".to_owned()),
                json_response(&json!({
                    "entries": [
                        {".tag": "file", "name": "0001.txt"},
                        {".tag": "deleted", "name": "gone.txt"},
                    ],
                    "cursor": "c2",
                    "has_more": false,
                })),
            ),
        ]);
        let client = DropboxClient::new(transport, DropboxToken::new("tok"));
        let files = client.list_files(&test_link(), "/abc351/a").expect("list");
        let rels: Vec<&str> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["in/0001.txt", "loose.in"]);
        // No request ever targeted the `etc` folder.
        assert!(
            !client
                .transport
                .request_paths()
                .iter()
                .any(|p| p.contains("etc"))
        );
    }

    #[test]
    fn list_files_paginates_with_cursor() {
        let transport = FakeTransport::new(vec![
            (
                "files/list_folder".to_owned(),
                Some("/p".to_owned()),
                json_response(&json!({
                    "entries": [{".tag": "file", "name": "a.in"}],
                    "cursor": "cur-1",
                    "has_more": true,
                })),
            ),
            (
                "files/list_folder/continue".to_owned(),
                None,
                json_response(&json!({
                    "entries": [{".tag": "file", "name": "b.in"}],
                    "cursor": "cur-2",
                    "has_more": false,
                })),
            ),
        ]);
        let client = DropboxClient::new(transport, DropboxToken::new("tok"));
        let files = client.list_files(&test_link(), "/p").expect("list");
        let rels: Vec<&str> = files.iter().map(|f| f.rel.as_str()).collect();
        assert_eq!(rels, ["a.in", "b.in"]);
    }

    #[test]
    fn list_files_maps_path_error_to_not_found() {
        let transport = FakeTransport::new(vec![(
            "files/list_folder".to_owned(),
            Some("/missing".to_owned()),
            HttpResponse {
                status: 409,
                url: String::new(),
                headers: vec![],
                body: br#"{"error_summary":"path/not_found/..","error":{".tag":"path","path":{".tag":"not_found"}}}"#
                    .to_vec(),
            },
        )]);
        let client = DropboxClient::new(transport, DropboxToken::new("tok"));
        assert!(matches!(
            client.list_files(&test_link(), "/missing"),
            Err(DropboxError::NotFound)
        ));
    }

    #[test]
    fn auth_errors_are_typed() {
        let transport = FakeTransport::new(vec![(
            "sharing/get_shared_link_metadata".to_owned(),
            None,
            HttpResponse {
                status: 401,
                url: String::new(),
                headers: vec![],
                body: b"{}".to_vec(),
            },
        )]);
        let client = DropboxClient::new(transport, DropboxToken::new("tok"));
        assert!(matches!(
            client.link_info(&test_link()),
            Err(DropboxError::Unauthorized { status: 401 })
        ));
    }

    #[test]
    fn link_info_distinguishes_file_and_folder() {
        let transport = FakeTransport::new(vec![(
            "sharing/get_shared_link_metadata".to_owned(),
            None,
            json_response(&json!({
                ".tag": "folder",
                "id": "id:folder1",
                "name": "abc351",
            })),
        )]);
        let client = DropboxClient::new(transport, DropboxToken::new("tok"));
        let info = client.link_info(&test_link()).expect("info");
        assert_eq!(info.kind, LinkKind::Folder);
        assert_eq!(info.id, "id:folder1");
    }

    #[test]
    fn download_uses_api_arg_header() {
        let transport = FakeTransport::new(vec![(
            "sharing/get_shared_link_file".to_owned(),
            None,
            HttpResponse {
                status: 200,
                url: String::new(),
                headers: vec![],
                body: b"1 2\n".to_vec(),
            },
        )]);
        let client = DropboxClient::new(transport, DropboxToken::new("tok"));
        let bytes = client
            .download(&test_link(), "/abc351/a/in/0001.txt")
            .expect("download");
        assert_eq!(bytes, b"1 2\n");
        let requests = client.transport.requests.lock().expect("requests");
        let arg = requests[0]
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("dropbox-api-arg"))
            .expect("api arg");
        let parsed: Value = serde_json::from_str(&arg.1).expect("arg json");
        assert_eq!(parsed["path"], "/abc351/a/in/0001.txt");
        // The token only ever appears in the Authorization header.
        assert!(
            requests[0]
                .headers
                .iter()
                .all(|(k, v)| k.eq_ignore_ascii_case("authorization") || !v.contains("tok"))
        );
    }
}
