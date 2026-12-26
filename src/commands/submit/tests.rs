//! Submit-boundary contract tests (#793 re-audit F3): a linked
//! package/metadata/source/case entry must be refused before the
//! submit body is read — and before `Client` exists, so nothing can
//! reach the network.

use std::fs;

use crate::state::WorkspaceRoot;
#[cfg(unix)]
use crate::workspace::ProblemRef;
use crate::workspace::init_project;
use crate::workspace::scope::ScopeKind;
use crate::workspace::{ContestProject, ProblemInfo, Scope};

use super::submit_solution_inner;

fn parsed_form(task: &str, options: &str, extra: &str) -> crate::parse::submit::SubmitForm {
    crate::parse::submit::parse_submit_form(&format!(
        r#"<form method="POST" action="/contests/abc350/submit">
        <input name="csrf_token" value="fixture-csrf">
        <input name="data.TaskScreenName" value="{task}">
        <select name="data.LanguageId">{options}</select>
        {extra}
        </form>"#,
    ))
    .expect("parse")
    .expect("form")
}

const RUST_OPTION: &str = r#"<option value="7481">Rust (1.89.0)</option>"#;
const ACCEPTED: &str = "HTTP/1.1 302 Found\r\nLocation: /contests/abc350/submissions/me\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

#[test]
fn preflight_sends_exact_rust_id_task_and_source_once() {
    let (_dir, root, scope) = fixture();
    let problem = crate::workspace::scope::select_problem(&scope, Some("a")).expect("problem");
    let source = "fn main() {}\n";
    fs::create_dir_all(problem.source_path().parent().expect("src")).expect("src dir");
    fs::write(problem.source_path(), source).expect("source");
    let form = parsed_form(
        problem.task(),
        &format!(r#"<option value="3010" selected>Python (3.11.0)</option>{RUST_OPTION}"#),
        "",
    );
    let plan =
        super::preflight::plan_for_form(&root, problem, source.to_owned(), "rust", &form, true)
            .expect("verified plan");
    let client = crate::http::Client::new(root);
    let (result, request) = post_to_fixture(ACCEPTED, |endpoint| {
        super::post_plan(&client, endpoint, &plan, form.csrf_token)
    });
    result.expect("accepted");
    assert!(request.starts_with("POST /contests/abc350/submit "));
    let body = request.split_once("\r\n\r\n").expect("form body").1;
    assert_eq!(
        body,
        "csrf_token=fixture-csrf&data.TaskScreenName=abc350_a&data.LanguageId=7481&sourceCode=fn%20main%28%29%20%7B%7D%0A"
    );
}

#[test]
fn wrong_ambiguous_challenged_or_edited_submission_cannot_reach_loopback() {
    use std::net::TcpListener;

    let (_dir, root, scope) = fixture();
    let problem = crate::workspace::scope::select_problem(&scope, Some("a")).expect("problem");
    let source = "fn main() {}\n";
    fs::create_dir_all(problem.source_path().parent().expect("src")).expect("src dir");
    fs::write(problem.source_path(), source).expect("source");
    let client = crate::http::Client::new(root.clone());
    let listener = TcpListener::bind("127.0.0.1:0").expect("fixture");
    listener.set_nonblocking(true).expect("fixture sockets");
    let endpoint = format!(
        "http://{}/contests/abc350/submit",
        listener.local_addr().unwrap()
    );
    let plan_for = |form: &crate::parse::submit::SubmitForm| {
        super::preflight::plan_for_form(
            &root,
            problem.clone(),
            source.to_owned(),
            "rust",
            form,
            true,
        )
    };
    for (form, text) in [
        (parsed_form("abc350_b", RUST_OPTION, ""), "task abc350_a"),
        (
            parsed_form(
                "abc350_a",
                r#"<option value="3010">Python (3.11.0)</option>"#,
                "",
            ),
            "no matching versioned Rust",
        ),
        (
            parsed_form(
                "abc350_a",
                &format!(r#"{RUST_OPTION}<option value="7482">Rust (1.90.0)</option>"#),
                "",
            ),
            "ambiguous Rust",
        ),
        (
            parsed_form(
                "abc350_a",
                RUST_OPTION,
                r#"<div class="cf-turnstile"></div>"#,
            ),
            "requires browser authentication",
        ),
    ] {
        let error = plan_for(&form)
            .and_then(|plan| {
                super::require_direct_form(&plan.problem, &form, Some(&plan.language))?;
                super::post_plan(&client, &endpoint, &plan, form.csrf_token)
            })
            .expect_err("submission stopped");
        assert!(error.to_string().starts_with("not sent"), "{error}");
        assert!(error.to_string().contains(text), "{error}");
    }

    let confirmed_form = parsed_form("abc350_a", RUST_OPTION, "");
    let confirmed = plan_for(&confirmed_form).expect("confirmed");
    let changed = parsed_form(
        "abc350_a",
        r#"<option value="7482">Rust (1.89.0)</option>"#,
        "",
    );
    let changed = plan_for(&changed).expect("form resolved");
    let error = confirmed
        .check_language(&changed.language)
        .expect_err("official ID changed");
    assert!(error.to_string().contains("ID 7481"), "{error}");
    assert!(error.to_string().contains("ID 7482"), "{error}");

    fs::write(problem.source_path(), "fn main() { panic!(); }").expect("edit after confirmation");
    let error = super::post_plan(&client, &endpoint, &confirmed, confirmed_form.csrf_token)
        .expect_err("source edit stops POST");
    assert!(
        error
            .to_string()
            .contains("not sent: target or source changed"),
        "{error}"
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn challenged_form_returns_manual_instructions_without_credentials() {
    let (_dir, _root, scope) = fixture();
    let problem = crate::workspace::scope::select_problem(&scope, Some("a")).expect("problem");
    let html = r#"
        <form action="/contests/abc350/submit" method="POST">
          <input name="csrf_token" value="fixture-csrf">
          <input name="data.TaskScreenName" value="abc350_a">
          <select name="data.LanguageId"><option value="6123">Rust (1.85.0)</option></select>
          <div class="cf-turnstile" data-sitekey="fixture-sitekey"></div>
        </form>"#;
    let form = crate::parse::submit::parse_submit_form(html)
        .expect("parse")
        .expect("submit form");
    let err = super::require_direct_form(&problem, &form, None).expect_err("manual recovery");
    let message = err.to_string();
    assert!(message.starts_with("not sent:"));
    assert!(message.contains("abc350_a"));
    assert!(message.contains("browser selection unverified"));
    assert_eq!(err.browser_url(), Some(problem.url()));
    for forbidden in [
        "fixture-csrf",
        "fixture-sitekey",
        "#atc-",
        "cf-turnstile-response",
    ] {
        assert!(!message.contains(forbidden), "{forbidden}");
    }
}

#[test]
fn post_once_classifies_success_rejection_and_lost_response_on_loopback() {
    let (_dir, root, scope) = fixture();
    let problem = crate::workspace::scope::select_problem(&scope, Some("a")).expect("problem");
    let client = crate::http::Client::new(root);
    for (response, expected) in [
        (ACCEPTED, None),
        (
            "HTTP/1.1 302 Found\r\nLocation: /contests/other/submissions/me\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            Some("submit outcome unknown"),
        ),
        (
            "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            Some("AtCoder rejected"),
        ),
        ("", Some("submit outcome unknown")),
    ] {
        let (result, request) = post_to_fixture(response, |endpoint| {
            super::post_once(&client, endpoint, &problem, &[])
        });
        assert!(request.starts_with("POST /contests/abc350/submit "));
        match expected {
            None => result.expect("accepted"),
            Some(text) => {
                let error = result.expect_err(text).to_string();
                assert!(error.contains(text), "{error}");
                if text == "submit outcome unknown" {
                    assert!(error.contains("/contests/abc350/submissions/me"));
                }
            }
        }
    }
}

fn post_to_fixture(
    response: &'static str,
    send: impl FnOnce(&str) -> crate::error::Result<()>,
) -> (crate::error::Result<()>, String) {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
    let addr = listener.local_addr().expect("fixture address");
    std::thread::scope(|scope| {
        let server = scope.spawn(|| {
            let (mut stream, _) = listener.accept().expect("accept fixture");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("read timeout");
            let mut reader = BufReader::new(&mut stream);
            let mut request = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).expect("request header") > 0);
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().expect("content length");
                }
                request.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).expect("request body");
            request.push_str(&String::from_utf8(body).expect("UTF-8 form"));
            stream
                .write_all(response.as_bytes())
                .expect("fixture response");
            request
        });
        let endpoint = format!("http://{addr}/contests/abc350/submit");
        let result = send(&endpoint);
        let request = server.join().expect("fixture thread");
        listener.set_nonblocking(true).expect("no retry check");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        (result, request)
    })
}

fn write_problem(dir: &std::path::Path, contest: &str, task: &str) {
    fs::create_dir_all(dir).expect("mkdir problem");
    let info = ProblemInfo {
        contest: contest.to_owned(),
        task: task.to_owned(),
        url: format!("https://atcoder.jp/contests/{contest}/tasks/{task}"),
        time_limit: None,
        memory_limit: None,
        score: None,
        samples: 0,
    };
    fs::write(
        dir.join("problem.json"),
        serde_json::to_string(&info).expect("json"),
    )
    .expect("write problem.json");
}

/// Workspace root + one contest package holding problem `a`.
fn fixture() -> (tempfile::TempDir, WorkspaceRoot, Scope) {
    let dir = tempfile::tempdir().expect("tempdir");
    init_project(dir.path()).expect("init");
    let root = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        atc_dir: dir.path().join(".atc"),
    };
    let package = root.root.join("abc350");
    fs::create_dir_all(&package).expect("mkdir package");
    fs::write(
        package.join("Cargo.toml"),
        "[package]\nname = \"abc350\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("manifest");
    write_problem(&package.join("cases/a"), "abc350", "abc350_a");
    let scope = Scope {
        root: root.clone(),
        kind: ScopeKind::Contest(ContestProject {
            dir: package,
            name: "abc350".to_owned(),
        }),
    };
    (dir, root, scope)
}

#[cfg(unix)]
#[test]
fn linked_source_is_refused_before_any_client_or_post() {
    let (_dir, root, scope) = fixture();
    let package = root.root.join("abc350");
    let outside = root.root.join("outside-secret.rs");
    fs::write(&outside, "fn main() { println!(\"outside\"); }\n").expect("sentinel");
    fs::create_dir_all(package.join("src")).expect("mkdir src");
    std::os::unix::fs::symlink(&outside, package.join("src/a.rs")).expect("symlink");

    // `submit_solution_inner` verifies the problem boundary before
    // `Client::new`/`ensure_authenticated` — the sentinel bytes can
    // never become a POST body and no request is ever attempted.
    let err = submit_solution_inner(&root, &scope, Some("a"), None, None, &|_| {}, &|_| {})
        .expect_err("linked source must be refused");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
}

#[cfg(unix)]
#[test]
fn linked_problem_metadata_is_refused_before_any_client_or_post() {
    let (_dir, root, _scope) = fixture();
    let package = root.root.join("abc350");
    let outside = root.root.join("outside");
    fs::create_dir_all(&outside).expect("mkdir outside");
    write_problem(&outside, "abc999", "abc999_a");
    fs::create_dir_all(package.join("src")).expect("mkdir src");
    fs::write(package.join("src/a.rs"), "fn main() {}\n").expect("src");
    let case_dir = package.join("cases/a");
    fs::remove_file(case_dir.join("problem.json")).expect("rm json");
    std::os::unix::fs::symlink(outside.join("problem.json"), case_dir.join("problem.json"))
        .expect("symlink json");

    // Problem scope resolves the `ProblemRef` directly (scope
    // resolution would refuse the linked metadata earlier — both
    // paths fail before `Client::new`). `verify_files` then refuses
    // the linked `problem.json` itself.
    let problem = ProblemRef {
        package: package.clone(),
        label: "a".to_owned(),
        info: ProblemInfo {
            contest: "abc350".to_owned(),
            task: "abc350_a".to_owned(),
            url: "https://atcoder.jp/contests/abc350/tasks/abc350_a".to_owned(),
            time_limit: None,
            memory_limit: None,
            score: None,
            samples: 0,
        },
    };
    let scope = Scope {
        root: root.clone(),
        kind: ScopeKind::Problem {
            contest: ContestProject {
                dir: package,
                name: "abc350".to_owned(),
            },
            problem,
        },
    };
    let err = submit_solution_inner(&root, &scope, None, None, None, &|_| {}, &|_| {})
        .expect_err("linked metadata must be refused");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
}

#[cfg(windows)]
#[test]
fn junctioned_source_dir_is_refused_before_any_client_or_post() {
    let (_dir, root, scope) = fixture();
    let package = root.root.join("abc350");
    let outside = root.root.join("outside-src");
    fs::create_dir_all(&outside).expect("mkdir outside");
    fs::write(outside.join("a.rs"), "fn main() {}\n").expect("outside src");
    // Reparse-point equivalent of the unix symlink cases: `src/`
    // itself is a junction, so `verify_files` must refuse before
    // `Client` exists even though problem metadata resolves cleanly.
    crate::workspace::boundary::junction_for_test(&package.join("src"), &outside);

    let err = submit_solution_inner(&root, &scope, Some("a"), None, None, &|_| {}, &|_| {})
        .expect_err("junctioned case dir must be refused");
    assert!(err.to_string().contains("symlink/junction"), "{err}");
}
