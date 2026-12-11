//! Persistent loopback bridge between the `ac` daemon and the paired
//! `ac AtCoder session bridge` browser extension (issue #494).
//!
//! `AtCoder` gates source submission behind Cloudflare Turnstile, whose
//! token can only be minted inside a real browser on `atcoder.jp`. The
//! daemon hosts a long-lived `127.0.0.1` listener for the process
//! lifetime; the extension stores a service pairing (`port` + token,
//! delivered once through an `atcoder.jp` URL fragment) in
//! `chrome.storage.local` and long-polls
//! `/auth/turnstile/poll`. When the submission pipeline needs a token it
//! registers a pending request on the [`TurnstileBroker`]; the next poll
//! receives `{request_id, sitekey}`, the extension mints the token in an
//! `atcoder.jp` tab, and POSTs it back to `/auth/turnstile/result`.
//!
//! The service token is deliberately separate from the one-time login
//! pairing: it authorizes Turnstile token requests only and can never
//! deliver cookie material. Port and token persist in `.ac/bridge.json`
//! (mode 0600) so pairings survive daemon restarts.

use std::collections::HashMap;
use std::io::{Error, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use ac_services::submit::TurnstileTokenSource;
use serde_json::{Value, json};

const POLL_PATH: &str = "/auth/turnstile/poll";
const RESULT_PATH: &str = "/auth/turnstile/result";
const BRIDGE_FILE: &str = "bridge.json";
const MAX_HEADERS: usize = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;
/// Upper bound for one pending Turnstile request; covers extension
/// service-worker wake-up plus tab creation and widget rendering.
const REQUEST_TTL: Duration = Duration::from_secs(130);
/// How long `submit` waits for the extension to deliver a token.
const TOKEN_TIMEOUT: Duration = Duration::from_secs(110);
/// A poller is "paired" while it has contacted the bridge within this
/// window; extension polls run continuously while the browser lives.
const POLLER_FRESHNESS: Duration = Duration::from_secs(150);
/// Long-poll ceiling the server honours; the extension asks for ~20s.
const MAX_POLL_WAIT: Duration = Duration::from_secs(30);
/// Preferred port range, derived deterministically from the project
/// path so pairings survive daemon restarts.
const PORT_BASE: u16 = 41000;
const PORT_SPAN: u16 = 9000;

static REQUEST_IDS: AtomicU64 = AtomicU64::new(1);

/// Persisted bridge coordinates the extension pairing refers to.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct BridgeInfo {
    /// Loopback port the daemon bridge listens on.
    pub port: u16,
    /// Service token required on every bridge request.
    pub service_token: String,
}

/// `.ac/bridge.json` location for a project `ac` directory.
#[must_use]
pub fn bridge_file(ac_dir: &Path) -> PathBuf {
    ac_dir.join(BRIDGE_FILE)
}

/// Reads the persisted bridge coordinates, if any.
#[must_use]
pub fn load_info(ac_dir: &Path) -> Option<BridgeInfo> {
    let text = std::fs::read_to_string(bridge_file(ac_dir)).ok()?;
    let info: BridgeInfo = serde_json::from_str(&text).ok()?;
    (info.port != 0 && !info.service_token.is_empty()).then_some(info)
}

/// The `atcoder.jp` URL fragment fragment (`ac-service=<port>.<token>`)
/// that pairs the extension with this project's daemon bridge, when the
/// bridge has been started at least once.
#[must_use]
pub fn service_pairing_fragment(ac_dir: &Path) -> Option<String> {
    load_info(ac_dir).map(|info| format!("ac-service={}.{}", info.port, info.service_token))
}

/// Full pairing URL to open in a supported browser.
#[must_use]
pub fn service_pairing_url(ac_dir: &Path) -> Option<String> {
    service_pairing_fragment(ac_dir).map(|fragment| format!("https://atcoder.jp/#{fragment}"))
}

/// Starts the daemon bridge and returns its broker. The listener binds
/// the persisted port when possible so existing extension pairings stay
/// valid across restarts; on collision it falls back to nearby ports,
/// then ephemeral, and rewrites `bridge.json` — a changed port requires
/// re-pairing, which the submit path surfaces as a clear error.
///
/// # Errors
///
/// Returns an I/O error when the credential file cannot be written or no
/// loopback port can be bound.
pub fn start(ac_dir: &Path) -> std::io::Result<Arc<TurnstileBroker>> {
    let existing = load_info(ac_dir);
    let service_token = match existing.as_ref() {
        Some(info) => info.service_token.clone(),
        None => service_token()?,
    };
    let preferred = existing
        .as_ref()
        .map_or_else(|| preferred_port(ac_dir), |info| info.port);
    let (listener, port) = bind_bridge(preferred)?;
    let info = BridgeInfo {
        port,
        service_token,
    };
    persist_info(ac_dir, &info)?;
    let broker = Arc::new(TurnstileBroker::new(info));
    let served = Arc::clone(&broker);
    std::thread::spawn(move || serve(&listener, &served));
    Ok(broker)
}

/// Deterministic preferred port for a project path (FNV-1a folded into
/// [`PORT_SPAN`]).
fn preferred_port(ac_dir: &Path) -> u16 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in ac_dir.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    PORT_BASE + u16::try_from(hash % u64::from(PORT_SPAN)).unwrap_or(0)
}

fn service_token() -> std::io::Result<String> {
    use std::fmt::Write as _;

    let mut bytes = [0_u8; 24];
    getrandom::fill(&mut bytes)
        .map_err(|err| Error::other(format!("cannot generate service token: {err}")))?;
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(token, "{byte:02x}");
    }
    Ok(token)
}

fn bind_bridge(preferred: u16) -> std::io::Result<(TcpListener, u16)> {
    for offset in 0..8_u16 {
        let port = preferred.checked_add(offset).unwrap_or(preferred);
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
            return listener.local_addr().map(|addr| (listener, addr.port()));
        }
    }
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

fn persist_info(ac_dir: &Path, info: &BridgeInfo) -> std::io::Result<()> {
    std::fs::create_dir_all(ac_dir)?;
    let path = bridge_file(ac_dir);
    let tmp = ac_dir.join(".bridge.json.tmp");
    let json = serde_json::to_vec_pretty(info)
        .map_err(|err| Error::new(ErrorKind::InvalidData, err.to_string()))?;
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(&json)?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

struct PendingRequest {
    sitekey: String,
    created: Instant,
    delivered: bool,
    result: Option<Result<String, String>>,
}

#[derive(Default)]
struct BrokerState {
    pending: HashMap<u64, PendingRequest>,
    last_poll: Option<Instant>,
}

/// Matchmaker between `submit` token requests and extension polls.
///
/// The broker is shared between the HTTP accept threads and the IPC
/// handlers that run the submission pipeline; all state sits behind one
/// mutex with a single condition variable.
pub struct TurnstileBroker {
    info: BridgeInfo,
    state: Mutex<BrokerState>,
    cond: Condvar,
}

impl TurnstileBroker {
    fn new(info: BridgeInfo) -> Self {
        Self {
            info,
            state: Mutex::new(BrokerState::default()),
            cond: Condvar::new(),
        }
    }

    /// Registers a token request and blocks until the extension answers
    /// or the request expires.
    fn request_token(&self, sitekey: &str, timeout: Duration) -> Result<String, String> {
        let id = REQUEST_IDS.fetch_add(1, Ordering::Relaxed);
        {
            let mut state = self.lock_state();
            state.pending.insert(
                id,
                PendingRequest {
                    sitekey: sitekey.to_owned(),
                    created: Instant::now(),
                    delivered: false,
                    result: None,
                },
            );
        }
        self.cond.notify_all();
        let deadline = Instant::now() + timeout;
        let mut state = self.lock_state();
        loop {
            if let Some(pending) = state.pending.get(&id) {
                if let Some(result) = &pending.result {
                    let result = result.clone();
                    state.pending.remove(&id);
                    return result;
                }
            } else {
                return Err("browser challenge request expired".to_owned());
            }
            let now = Instant::now();
            if now >= deadline {
                state.pending.remove(&id);
                return Err(
                    "the browser extension did not answer the Turnstile challenge; \
                     is the 'ac AtCoder session bridge' extension installed and paired?"
                        .to_owned(),
                );
            }
            let wait = (deadline - now).min(REQUEST_TTL);
            let (guard, _) = self
                .cond
                .wait_timeout(state, wait)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state = guard;
        }
    }

    /// Long-poll entry point: returns the oldest undelivered request
    /// once one exists, or `None` after `wait` elapses. Every call marks
    /// the poller as recently seen for [`Self::has_poller`].
    fn poll(&self, wait: Duration) -> Option<(u64, String)> {
        let wait = wait.min(MAX_POLL_WAIT);
        let deadline = Instant::now() + wait;
        let mut state = self.lock_state();
        state.last_poll = Some(Instant::now());
        loop {
            state.pending.retain(|_, pending| {
                pending.created.elapsed() < REQUEST_TTL || pending.result.is_some()
            });
            if let Some((id, pending)) = state
                .pending
                .iter_mut()
                .find(|(_, pending)| !pending.delivered && pending.result.is_none())
            {
                pending.delivered = true;
                return Some((*id, pending.sitekey.clone()));
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (guard, _) = self
                .cond
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state = guard;
            state.last_poll = Some(Instant::now());
        }
    }

    /// Delivers the extension's mint result for `request_id`.
    fn complete(&self, request_id: u64, result: Result<String, String>) -> bool {
        let mut state = self.lock_state();
        let Some(pending) = state.pending.get_mut(&request_id) else {
            return false;
        };
        if pending.result.is_some() {
            return false;
        }
        pending.result = Some(result);
        drop(state);
        self.cond.notify_all();
        true
    }

    /// `true` while an extension poller has been seen recently.
    pub fn has_poller(&self) -> bool {
        self.lock_state()
            .last_poll
            .is_some_and(|last| last.elapsed() < POLLER_FRESHNESS)
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, BrokerState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl TurnstileTokenSource for TurnstileBroker {
    fn turnstile_token(&self, sitekey: &str) -> Result<String, String> {
        self.request_token(sitekey, TOKEN_TIMEOUT)
    }

    fn paired(&self) -> bool {
        self.has_poller()
    }
}

fn serve(listener: &TcpListener, broker: &Arc<TurnstileBroker>) {
    let broker = Arc::clone(broker);
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            continue;
        };
        let broker = Arc::clone(&broker);
        std::thread::spawn(move || {
            let _ = handle_connection(stream, &broker);
        });
    }
}

fn handle_connection(mut stream: TcpStream, broker: &TurnstileBroker) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let Ok(request) = read_http_request(&mut stream) else {
        return write_response(
            &mut stream,
            "400 Bad Request",
            br#"{"error":"invalid request"}"#,
        );
    };
    if !is_loopback_host(request.host.as_deref()) {
        return write_response(
            &mut stream,
            "403 Forbidden",
            br#"{"error":"forbidden host"}"#,
        );
    }
    let (path, query) = request.path.split_once('?').unwrap_or((&request.path, ""));
    if request.method == "GET" && path == POLL_PATH {
        return handle_poll(&mut stream, broker, query);
    }
    if request.method == "POST" && path == RESULT_PATH {
        return handle_result(&mut stream, broker, &request.body);
    }
    write_response(&mut stream, "404 Not Found", br#"{"error":"not found"}"#)
}

fn handle_poll(
    stream: &mut TcpStream,
    broker: &TurnstileBroker,
    query: &str,
) -> std::io::Result<()> {
    let params = query_params(query);
    if params.get("token").map(String::as_str) != Some(broker.info.service_token.as_str()) {
        return write_response(
            stream,
            "403 Forbidden",
            br#"{"error":"invalid service token"}"#,
        );
    }
    let max_wait_ms = u64::try_from(MAX_POLL_WAIT.as_millis()).unwrap_or(u64::MAX);
    let wait_ms = params
        .get("wait_ms")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(20_000)
        .min(max_wait_ms);
    match broker.poll(Duration::from_millis(wait_ms)) {
        Some((request_id, sitekey)) => {
            let body = json!({ "request_id": request_id, "sitekey": sitekey });
            let bytes = serde_json::to_vec(&body).unwrap_or_default();
            write_response(stream, "200 OK", &bytes)
        }
        None => write_response(stream, "204 No Content", b""),
    }
}

fn handle_result(
    stream: &mut TcpStream,
    broker: &TurnstileBroker,
    body: &[u8],
) -> std::io::Result<()> {
    let Ok(payload) = serde_json::from_slice::<Value>(body) else {
        return write_response(stream, "400 Bad Request", br#"{"error":"invalid json"}"#);
    };
    if payload["token"].as_str() != Some(broker.info.service_token.as_str()) {
        return write_response(
            stream,
            "403 Forbidden",
            br#"{"error":"invalid service token"}"#,
        );
    }
    let request_id = payload["request_id"].as_u64().unwrap_or(0);
    let result = match payload["turnstile_token"].as_str() {
        Some(token) if !token.is_empty() => Ok(token.to_owned()),
        _ => Err(payload["error"]
            .as_str()
            .unwrap_or("the browser extension failed to mint a Turnstile token")
            .to_owned()),
    };
    if broker.complete(request_id, result) {
        write_response(stream, "200 OK", br#"{"ok":true}"#)
    } else {
        write_response(stream, "404 Not Found", br#"{"error":"unknown request"}"#)
    }
}

fn query_params(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            Some((name.to_owned(), value.to_owned()))
        })
        .collect()
}

struct HttpRequest {
    method: String,
    path: String,
    host: Option<String>,
    body: Vec<u8>,
}

fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, Error> {
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte)?;
        head.push(byte[0]);
        if head.len() > MAX_HEADERS {
            return Err(Error::new(ErrorKind::InvalidData, "oversized request"));
        }
    }
    let head_text = String::from_utf8_lossy(&head);
    let mut lines = head_text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();
    let version = parts.next().unwrap_or_default();
    if method.is_empty() || path.is_empty() || !version.starts_with("HTTP/") {
        return Err(Error::new(ErrorKind::InvalidData, "invalid request line"));
    }
    let mut content_length = None;
    let mut host = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.trim().parse::<usize>().ok();
        } else if name.eq_ignore_ascii_case("host") {
            host = Some(value.trim().to_owned());
        }
    }
    let length = if method == "POST" {
        content_length.ok_or_else(|| Error::new(ErrorKind::InvalidData, "missing length"))?
    } else {
        content_length.unwrap_or(0)
    };
    if length > MAX_BODY {
        return Err(Error::new(ErrorKind::InvalidData, "oversized body"));
    }
    let mut body = vec![0_u8; length];
    stream.read_exact(&mut body)?;
    Ok(HttpRequest {
        method,
        path,
        host,
        body,
    })
}

fn is_loopback_host(host: Option<&str>) -> bool {
    host.is_some_and(|host| host == "127.0.0.1" || host.starts_with("127.0.0.1:"))
}

fn write_response(stream: &mut TcpStream, status: &str, body: &[u8]) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn broker() -> Arc<TurnstileBroker> {
        Arc::new(TurnstileBroker::new(BridgeInfo {
            port: 1,
            service_token: "tok".to_owned(),
        }))
    }

    #[test]
    fn broker_delivers_pending_request_to_poller() {
        let broker = broker();
        let requester = {
            let broker = Arc::clone(&broker);
            std::thread::spawn(move || broker.request_token("sitekey", Duration::from_secs(5)))
        };
        // Wait until the request is registered, then poll and complete.
        let deadline = Instant::now() + Duration::from_secs(5);
        let (request_id, sitekey) = loop {
            if let Some(pair) = broker.poll(Duration::from_millis(100)) {
                break pair;
            }
            assert!(Instant::now() < deadline, "request never became pending");
        };
        assert_eq!(sitekey, "sitekey");
        assert!(broker.complete(request_id, Ok("token-1".to_owned())));
        assert_eq!(
            requester.join().expect("requester"),
            Ok("token-1".to_owned())
        );
    }

    #[test]
    fn broker_reports_extension_failure() {
        let broker = broker();
        let requester = {
            let broker = Arc::clone(&broker);
            std::thread::spawn(move || broker.request_token("sitekey", Duration::from_secs(5)))
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let (request_id, _) = loop {
            if let Some(pair) = broker.poll(Duration::from_millis(100)) {
                break pair;
            }
            assert!(Instant::now() < deadline);
        };
        assert!(broker.complete(request_id, Err("mint failed".to_owned())));
        assert_eq!(
            requester.join().expect("requester"),
            Err("mint failed".to_owned())
        );
    }

    #[test]
    fn broker_times_out_without_poller() {
        let broker = broker();
        let result = broker.request_token("sitekey", Duration::from_millis(50));
        assert!(result.is_err());
    }

    #[test]
    fn poll_marks_poller_recent() {
        let broker = broker();
        assert!(!broker.has_poller());
        assert!(broker.poll(Duration::from_millis(1)).is_none());
        assert!(broker.has_poller());
    }

    #[test]
    fn preferred_port_is_stable_and_in_range() {
        let dir = Path::new("/tmp/ac-test-project");
        let port = preferred_port(dir);
        assert!((PORT_BASE..PORT_BASE + PORT_SPAN).contains(&port));
        assert_eq!(port, preferred_port(dir));
    }
}
