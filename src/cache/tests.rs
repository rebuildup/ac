use super::*;

#[test]
fn stale_at_ttl_boundaries() {
    let now = 1_000_000;
    assert!(stale_at(None, now, 100));
    assert!(!stale_at(Some(now - 50), now, 100));
    assert!(stale_at(Some(now - 101), now, 100));
    assert!(!stale_at(Some(now + 10), now, 100)); // clock skew: fresh
}

#[test]
fn diffs_roundtrip_compact() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = dir.path().join(".atc");
    fs::create_dir_all(&state_dir).expect("mkdir");
    let project = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        atc_dir: state_dir,
    };
    assert!(diffs_stale(&project));
    let path = diffs_file(&project);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir cache");
    fs::write(&path, r#"{"abc001_a":312}"#).expect("write");
    let diffs = load_diffs(&project);
    assert_eq!(diffs.get("abc001_a"), Some(&312));
    assert!(!diffs_stale(&project));
}

fn temp_project() -> (tempfile::TempDir, WorkspaceRoot) {
    let dir = tempfile::tempdir().expect("tempdir");
    let atc_dir = dir.path().join(".atc");
    fs::create_dir_all(atc_dir.join("cache")).expect("mkdir cache");
    let project = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        atc_dir,
    };
    (dir, project)
}

#[test]
fn history_cache_roundtrip_and_ttl() {
    let (_dir, project) = temp_project();
    assert!(history_stale(&project, "me"));
    // Raw history/json payload is stored verbatim and parsed on
    // load; malformed content degrades to `None`.
    let raw = r#"[{"ContestScreenName":"abc001.contest.atcoder.jp","ContestName":"ABC 001","EndTime":"2024-01-07T21:00:00+09:00","Place":10,"OldRating":0,"NewRating":800,"Performance":2000,"IsRated":true}]"#;
    fs::write(history_file(&project, "me"), raw).expect("write");
    assert!(!history_stale(&project, "me"));
    let history = load_history(&project, "me").expect("history");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].contest, "abc001");
    assert_eq!(history[0].new_rating, 800);
    fs::write(history_file(&project, "me"), "not json").expect("write");
    assert!(load_history(&project, "me").is_none());
}

#[test]
fn refresh_rejects_invalid_handle_before_fetch() {
    let (_dir, project) = temp_project();
    // Validation runs before any network I/O, so these fail fast
    // even with no connectivity.
    for bad in ["", "has space", "a&b=1", "../x", "handle!"] {
        let err = refresh_history(&project, bad).expect_err("history must reject");
        assert!(err.to_string().contains("invalid account handle"), "{err}");
        let err = refresh_submissions(&project, bad).expect_err("submissions must reject");
        assert!(err.to_string().contains("invalid account handle"), "{err}");
    }
    assert!(valid_handle("abc_123-X"));
}

#[test]
fn submissions_cache_roundtrip_and_ttl() {
    let (_dir, project) = temp_project();
    assert!(submissions_stale(&project, "me"));
    let subs = vec![Submission {
        id: 1,
        contest: "abc001".to_owned(),
        problem: "abc001_a".to_owned(),
        epoch_second: 1_700_000_000,
        result: "AC".to_owned(),
        language: "Rust".to_owned(),
        exec_ms: Some(12),
    }];
    let bytes = serde_json::to_vec(&subs).expect("serialize");
    fs::write(submissions_file(&project, "me"), bytes).expect("write");
    assert!(!submissions_stale(&project, "me"));
    assert_eq!(load_submissions(&project, "me"), subs);
    fs::write(submissions_file(&project, "me"), "{").expect("write");
    assert_eq!(load_submissions(&project, "me").len(), 0);
    // Handles are sanitized into the filename.
    assert_ne!(history_file(&project, "a/b"), history_file(&project, "ab"));
}

/// One-shot server replying `body` with a correct content-length.
fn serve_body(body: &'static [u8]) -> String {
    use std::io::Write as _;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut buf = [0u8; 1024];
        let mut acc = Vec::new();
        while !acc.windows(4).any(|w| w == b"\r\n\r\n") {
            match std::io::Read::read(&mut stream, &mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => acc.extend_from_slice(&buf[..n]),
            }
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
    });
    format!("http://{addr}/")
}

/// Server that answers headers then trickles body bytes forever.
fn serve_trickle() -> String {
    use std::io::Write as _;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut buf = [0u8; 1024];
        let mut acc = Vec::new();
        while !acc.windows(4).any(|w| w == b"\r\n\r\n") {
            match std::io::Read::read(&mut stream, &mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => acc.extend_from_slice(&buf[..n]),
            }
        }
        let head = "HTTP/1.1 200 OK\r\ncontent-length: 1000000\r\nconnection: close\r\n\r\n";
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        loop {
            if stream.write_all(b"x").is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    format!("http://{addr}/")
}

#[test]
fn fetch_text_reads_complete_body() {
    let url = serve_body(b"hello cache");
    let text = fetch_text_within(&url, Duration::from_secs(5)).expect("fetch");
    assert_eq!(text, "hello cache");
}

/// Regression for #683: a trickling body must hit the total
/// deadline instead of blocking the worker forever.
#[test]
fn fetch_text_bounds_trickling_body() {
    let url = serve_trickle();
    let started = std::time::Instant::now();
    let err =
        fetch_text_within(&url, Duration::from_millis(300)).expect_err("trickling body must fail");
    // The contract is a bounded failure, not a specific message: the
    // surfaced error differs across platforms (ureq deadline text on
    // unix, a raw os error like WSAETIMEDOUT on Windows) and locales.
    // A healthy run takes ~300ms (the cap); an unrelated fast failure
    // (DNS, connect) would return almost immediately.
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(200) && elapsed < Duration::from_secs(10),
        "fetch_text returned after {elapsed:?} with: {err}"
    );
}
