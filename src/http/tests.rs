use super::*;
use std::io::{Read, Write};

#[test]
fn form_encoding() {
    assert_eq!(encode("a b&c=d"), "a%20b%26c%3Dd");
    assert_eq!(encode("rust (1.85)"), "rust%20%281.85%29");
}

/// Reader that yields one byte per `delay` — under every
/// per-operation timeout but over any total deadline.
struct Trickle {
    remaining: usize,
    delay: Duration,
}

impl std::io::Read for Trickle {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        std::thread::sleep(self.delay);
        buf[0] = b'x';
        self.remaining -= 1;
        Ok(1)
    }
}

#[test]
fn body_read_completes_under_deadline() {
    let reader = Trickle {
        remaining: 4,
        delay: Duration::from_millis(1),
    };
    let body = read_body("http://test/", reader, Duration::from_secs(5)).expect("body");
    assert_eq!(body, b"xxxx");
}

#[test]
fn trickling_body_hits_total_deadline() {
    let reader = Trickle {
        remaining: 10_000,
        delay: Duration::from_millis(5),
    };
    let err = read_body("http://test/", reader, Duration::from_millis(60))
        .expect_err("trickle must be bounded");
    assert!(err.to_string().contains("exceeded"));
}

fn temp_project() -> (tempfile::TempDir, WorkspaceRoot) {
    let dir = tempfile::tempdir().expect("tempdir");
    let atc_dir = dir.path().join(".atc");
    std::fs::create_dir_all(&atc_dir).expect("mkdir .atc");
    let root = dir.path().to_path_buf();
    (dir, WorkspaceRoot { root, atc_dir })
}

/// Reads one request head plus its `Content-Length` body. Draining
/// the body matters on Windows: closing the socket with unread
/// received data sends RST, and the client sees os error 10054
/// instead of the scripted response.
fn drain_request(stream: &mut std::net::TcpStream) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let head_end = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map_or(buf.len(), |p| p + 4);
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let content_length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut received = buf.len() - head_end;
    while received < content_length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                received += n;
            }
        }
    }
}

/// Minimal one-shot HTTP/1.1 server: accepts a single connection,
/// reads the request, and replies `status` with optional
/// `set_cookie`/`location` headers plus a two-byte body. Returns
/// the `/settings` URL to hand to `Client::with_settings_url`.
fn serve_once(status: u16, set_cookie: Option<&str>, location: Option<&str>) -> String {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let set_cookie = set_cookie.map(str::to_owned);
    let location = location.map(str::to_owned);
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("read timeout");
        drain_request(&mut stream);
        let reason = if status == 200 { "OK" } else { "Found" };
        let mut head =
            format!("HTTP/1.1 {status} {reason}\r\ncontent-length: 2\r\nconnection: close\r\n");
        if let Some(cookie) = &set_cookie {
            head.push_str(&format!("set-cookie: {cookie}\r\n"));
        }
        if let Some(loc) = &location {
            head.push_str(&format!("location: {loc}\r\n"));
        }
        head.push_str("\r\nok");
        stream.write_all(head.as_bytes()).expect("write");
        stream.flush().ok();
    });
    format!("http://{addr}/settings")
}

/// A verified candidate commits exactly once — including a
/// `Set-Cookie` rotation observed during the check — as a fresh
/// login generation with no inherited handle.
#[test]
fn import_session_commits_verified_candidate() {
    let (_dir, project) = temp_project();
    let url = serve_once(200, Some("REVEL_SESSION=rotated; Path=/"), None);
    let client = Client::with_settings_url(project.clone(), url);
    let generation = client
        .import_session("candidate")
        .expect("import")
        .expect("generation");
    let info = crate::state::load_session_info(&project).expect("info");
    // The store holds the freshest cookie (post-rotation), under a
    // new generation, committed only after verification.
    assert_eq!(info.cookie, "rotated");
    assert_eq!(info.generation.as_deref(), Some(generation.as_str()));
    assert!(info.handle.is_none());
}

/// A rejected candidate never reaches `session.json`: the stored
/// credential — and its generation — survives the failed import
/// untouched, even though the candidate rode in the jar during
/// verification.
#[test]
fn rejected_import_preserves_stored_credential() {
    let (_dir, project) = temp_project();
    let stored_gen = crate::state::save_new_session(
        &project,
        "stored-cookie",
        &CredentialBase {
            had_session: false,
            generation: None,
        },
    )
    .expect("seed")
    .expect("commit");
    // Login redirect → classify_response rejects inside request.
    let url = serve_once(302, None, Some("/login"));
    let client = Client::with_settings_url(project.clone(), url);
    assert!(client.import_session("bad-candidate").is_err());
    let info = crate::state::load_session_info(&project).expect("info");
    assert_eq!(info.cookie, "stored-cookie");
    assert_eq!(info.generation.as_deref(), Some(stored_gen.as_str()));
}

/// The import commit is conditional on the credential state the
/// client observed: a concurrent login landing mid-verification
/// makes the commit a no-op — the verified candidate is discarded
/// and the newer credential survives untouched.
#[test]
fn stale_base_commit_preserves_newer_credential() {
    let (_dir, project) = temp_project();
    let gen_a = crate::state::save_new_session(
        &project,
        "stored-cookie",
        &CredentialBase {
            had_session: false,
            generation: None,
        },
    )
    .expect("seed")
    .expect("commit");
    // Client loads gen_a; a concurrent login then lands gen_b while
    // the candidate is still being verified.
    let url = serve_once(200, Some("REVEL_SESSION=rotated; Path=/"), None);
    let client = Client::with_settings_url(project.clone(), url);
    let gen_b = crate::state::save_new_session(
        &project,
        "newer-cookie",
        &CredentialBase {
            had_session: true,
            generation: Some(gen_a.clone()),
        },
    )
    .expect("concurrent login")
    .expect("commit");
    assert!(client.import_session("candidate").is_err());
    let info = crate::state::load_session_info(&project).expect("info");
    assert_eq!(info.cookie, "newer-cookie");
    assert_eq!(info.generation.as_deref(), Some(gen_b.as_str()));
}

/// Scripted server: serves `statuses` in order, one connection per
/// entry, counting total requests via the returned channel. Extra
/// connections after the script ends get the last status.
fn serve_script(statuses: Vec<u16>) -> (String, std::sync::mpsc::Receiver<usize>) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for (i, status) in statuses.iter().enumerate() {
            let (mut stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .expect("read timeout");
            drain_request(&mut stream);
            let _ = tx.send(i + 1);
            let reason = if *status == 200 { "OK" } else { "ERR" };
            let head = format!(
                "HTTP/1.1 {status} {reason}\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok"
            );
            stream.write_all(head.as_bytes()).expect("write");
            stream.flush().ok();
        }
    });
    (format!("http://{addr}/"), rx)
}

#[test]
fn authentication_without_a_saved_session_prompts_first_login_without_a_request() {
    let (_dir, project) = temp_project();
    let (url, requests) = serve_script(vec![200]);
    let client = Client::with_settings_url(project, url);
    let error = client.ensure_authenticated().expect_err("no saved session");
    assert_eq!(error.code(), 1);
    assert_eq!(
        error.to_string(),
        "not logged in to AtCoder; run `atc login` first"
    );
    assert!(matches!(
        requests.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    client.check_session().expect("fixture remains available");
}

#[test]
fn authentication_distinguishes_a_valid_saved_session_from_an_expired_one() {
    let (_dir, project) = temp_project();
    crate::state::save_new_session(
        &project,
        "stored-cookie",
        &CredentialBase {
            had_session: false,
            generation: None,
        },
    )
    .expect("seed")
    .expect("commit");
    let valid = Client::with_settings_url(project.clone(), serve_once(200, None, None));
    valid.ensure_authenticated().expect("valid session");

    let expired = Client::with_settings_url(project, serve_once(302, None, Some("/login")));
    let error = expired.ensure_authenticated().expect_err("expired session");
    assert_eq!(error.code(), 1);
    assert_eq!(
        error.to_string(),
        "AtCoder session expired; run `atc login` again"
    );
}

/// A `GET` that hits 429/5xx retries with backoff and returns the
/// first healthy response.
#[test]
fn get_retries_retryable_status_then_succeeds() {
    let (_dir, project) = temp_project();
    let (url, rx) = serve_script(vec![429, 503, 200]);
    let client = Client::new(project);
    let response = client.get(&url).expect("get");
    assert_eq!(response.status, 200);
    // Two retries then success: three requests total.
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).expect("req1"), 1);
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).expect("req2"), 2);
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).expect("req3"), 3);
}

/// Persistent failure returns the last response after the bounded
/// retry budget — callers still see the real status.
#[test]
fn get_gives_up_after_retry_budget() {
    let (_dir, project) = temp_project();
    let (url, _rx) = serve_script(vec![429, 429, 429, 429, 429]);
    let client = Client::new(project);
    let response = client.get(&url).expect("get");
    assert_eq!(response.status, 429);
}

/// `POST` is never retried: a 429 surfaces immediately so submit
/// flows cannot double-fire.
#[test]
fn post_never_retries() {
    let (_dir, project) = temp_project();
    let (url, rx) = serve_script(vec![429, 200]);
    let client = Client::new(project);
    let response = client
        .post_form(&url, &[("a".to_owned(), "b".to_owned())])
        .expect("post");
    assert_eq!(response.status, 429);
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).expect("req"), 1);
}
