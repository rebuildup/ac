//! `AtCoder` endpoint operations built on [`crate::http::Client`].
//!
//! Thin wrappers: fetch → parse → typed result. All URLs are relative
//! to [`crate::http::ATCODER_BASE`].

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::error::{AppError, Result};
use crate::http::{ATCODER_BASE, AuthState, Client};
use crate::parse::problem::{
    ProblemStatement, TaskSummary, parse_problem_statement, parse_task_list,
};
use crate::parse::site::{account_from_settings, extract_csrf_token, registerable};
use crate::parse::submit::{
    LanguageOption, PostOutcome, StatusClass, SubmissionRow, SubmitForm, classify_post_response,
    classify_status_html, parse_my_submissions, parse_submit_form,
};
use serde_json::Value;

/// `GET /contests/{contest}/tasks` → task list.
///
/// # Errors
///
/// Transport, HTTP, or parse failures.
pub fn task_list(client: &Client, contest: &str) -> Result<Vec<TaskSummary>> {
    let url = format!("{ATCODER_BASE}/contests/{contest}/tasks");
    let response = client.get(&url)?;
    if response.status != 200 {
        return Err(AppError::env(format!(
            "cannot fetch task list for `{contest}` (http {})",
            response.status
        )));
    }
    parse_task_list(&response.text())
}

/// `GET /contests/{contest}` → registration signal + CSRF token.
///
/// # Errors
///
/// Transport or HTTP failures.
pub fn contest_page(client: &Client, contest: &str) -> Result<ContestPage> {
    let url = format!("{ATCODER_BASE}/contests/{contest}");
    let response = client.get(&url)?;
    if response.status != 200 {
        return Err(AppError::env(format!(
            "cannot fetch contest `{contest}` (http {})",
            response.status
        )));
    }
    let html = response.text();
    Ok(ContestPage {
        registerable: registerable(&html, contest),
        csrf_token: extract_csrf_token(&html),
    })
}

/// Facts from `GET /contests/{contest}`.
#[derive(Debug)]
pub struct ContestPage {
    /// Page offers the register action (open contest, not entered).
    pub registerable: bool,
    /// Embedded CSRF token for the register POST.
    pub csrf_token: Option<String>,
}

/// Official contest registration: `POST /contests/{contest}/register`.
/// Never retried; ended contests never reach this (no register link).
///
/// # Errors
///
/// Auth, transport, or unexpected-status failures.
pub fn register(client: &Client, contest: &str) -> Result<RegisterOutcome> {
    client.ensure_authenticated()?;
    let page = contest_page(client, contest)?;
    let csrf = page.csrf_token.ok_or_else(|| {
        AppError::usage(format!(
            "contest `{contest}` page has no csrf_token; run `atc login` and retry"
        ))
    })?;
    let url = format!("{ATCODER_BASE}/contests/{contest}/register");
    let response = client.post_form(&url, &[("csrf_token".to_owned(), csrf)])?;
    Ok(match response.status {
        300..=399 => RegisterOutcome::Registered,
        200 => RegisterOutcome::AlreadyRegistered,
        status => {
            return Err(AppError::env(format!(
                "register POST for `{contest}` returned HTTP {status}"
            )));
        }
    })
}

/// Outcome of [`register`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisterOutcome {
    /// POST accepted (redirect away from register).
    Registered,
    /// Already entered (200 re-render).
    AlreadyRegistered,
}

/// `GET /contests/{contest}/tasks/{task}` → parsed statement.
///
/// # Errors
///
/// Transport, HTTP, or parse failures.
pub fn statement(client: &Client, contest: &str, task: &str) -> Result<ProblemStatement> {
    let url = format!("{ATCODER_BASE}/contests/{contest}/tasks/{task}");
    let response = client.get(&url)?;
    if response.status != 200 {
        return Err(AppError::env(format!(
            "cannot fetch problem `{task}` (http {})",
            response.status
        )));
    }
    parse_problem_statement(&response.text(), contest, task)
}

/// Maximum concurrent statement fetches in [`statements`].
const FETCH_WORKERS: usize = 4;

/// Fetches every `(contest, task)` statement with up to
/// [`FETCH_WORKERS`] concurrent requests (`std::thread::scope`, no
/// async runtime), reporting `done/total` progress through `phase`.
/// Results stay in target order; the first failure in that order is
/// returned once every fetch has settled.
///
/// # Errors
///
/// The first transport/HTTP/parse failure in target order.
pub fn statements(
    client: &Client,
    targets: &[(&str, &str)],
    phase: &(dyn Fn(&str) + Sync),
) -> Result<Vec<ProblemStatement>> {
    let total = targets.len();
    let slots: Vec<Mutex<Option<Result<ProblemStatement>>>> =
        targets.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..FETCH_WORKERS.min(total.max(1)) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&(contest, task)) = targets.get(index) else {
                        break;
                    };
                    let statement = statement(client, contest, task);
                    *slots[index]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(statement);
                    let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                    phase(&format!("fetching statements {finished}/{total}"));
                }
            });
        }
    });
    slots
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .unwrap_or_else(|| {
                    Err(AppError::env(
                        "statement fetch thread did not run".to_owned(),
                    ))
                })
        })
        .collect()
}

/// Fetches the submit form: task page first, `/contests/{c}/submit`
/// fallback.
///
/// # Errors
///
/// Transport, HTTP, or parse failures.
pub fn submit_form(client: &Client, contest: &str, task: &str) -> Result<SubmitForm> {
    let task_url = format!("{ATCODER_BASE}/contests/{contest}/tasks/{task}");
    if let Some(form) = client
        .get(&task_url)
        .ok()
        .filter(|r| r.status == 200)
        .and_then(|r| parse_submit_form(&r.text()).ok())
    {
        if form_usable(&form, task) {
            return Ok(form);
        }
    }
    let submit_url = format!("{ATCODER_BASE}/contests/{contest}/submit");
    let response = client.get(&submit_url)?;
    if response.status != 200 {
        return Err(AppError::env(format!(
            "cannot fetch submit form for `{contest}` (http {})",
            response.status
        )));
    }
    let form = parse_submit_form(&response.text())?;
    if !form_usable(&form, task) {
        return Err(AppError::env(format!(
            "submit form does not expose problem `{task}`"
        )));
    }
    Ok(form)
}

fn form_usable(form: &SubmitForm, task: &str) -> bool {
    !form.csrf_token.is_empty()
        && !form.languages.is_empty()
        && (form.tasks.is_empty() || form.tasks.iter().any(|t| t == task))
}

/// Resolves a language pattern against the live form options.
///
/// # Errors
///
/// [`AppError::usage`] on empty options, no match, or ambiguity.
pub fn resolve_language<'a>(form: &'a SubmitForm, query: &str) -> Result<&'a LanguageOption> {
    if form.languages.is_empty() {
        return Err(AppError::usage("submit form exposes no language options"));
    }
    let query_full = normalize_full(query);
    if query_full.is_empty() {
        return Err(AppError::usage(format!(
            "empty language pattern for `{query}`"
        )));
    }
    let query_base = normalize_base(&query_full);
    // Match tiers, most specific first: the full option name
    // (`Python (PyPy)` stays distinct from `Python`), then the
    // toolchain-stripped base (`C++ (GCC 12.2)` → `c++`), then
    // substring either direction. A tier only competes with itself,
    // so `python` resolves to `Python` even when `Python (PyPy)`
    // is also offered.
    let mut full_exact = Vec::new();
    let mut base_exact = Vec::new();
    let mut partial = Vec::new();
    for option in &form.languages {
        let name_full = normalize_full(&option.name);
        let name_base = normalize_base(&name_full);
        if name_full == query_full {
            full_exact.push(option);
        } else if name_base == query_base {
            base_exact.push(option);
        } else if name_full.contains(&query_full)
            || query_full.contains(&name_full)
            || name_base.contains(&query_base)
            || query_base.contains(&name_base)
        {
            partial.push(option);
        }
    }
    let pool = if !full_exact.is_empty() {
        full_exact
    } else if !base_exact.is_empty() {
        base_exact
    } else {
        partial
    };
    let chosen = match pool.as_slice() {
        [] => {
            return Err(AppError::usage(format!(
                "no language option matches `{query}`"
            )));
        }
        [option] => option,
        _ => {
            return Err(AppError::usage(format!(
                "language `{query}` is ambiguous: {}",
                pool.iter()
                    .map(|o| o.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
    };
    Ok(chosen)
}

/// Comparison form of a language name or pattern: lowercase,
/// `-`/`_` folded to spaces, whitespace collapsed. Parenthesized
/// tags are preserved here — [`normalize_base`] decides which to
/// strip.
fn normalize_full(value: &str) -> String {
    value
        .replace(['-', '_'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Base comparison form: [`normalize_full`] output minus a trailing
/// parenthesized toolchain tag that carries a version digit
/// (`(GCC 12.2)`), then canonicalized through common aliases
/// (`cpp`→`c++`, `csharp`→`c#`). Digit-less variant tags (`(PyPy)`,
/// `(Mono)`) survive so variants stay selectable.
fn normalize_base(full: &str) -> String {
    let mut base = full.to_owned();
    if let Some(open) = base.rfind('(') {
        let tag = &base[open..];
        if tag.ends_with(')') && tag.contains(|c: char| c.is_ascii_digit()) {
            base.truncate(open);
            base = base.trim_end().to_owned();
        }
    }
    canonical(&base).to_owned()
}

/// Maps common language aliases onto the canonical base name.
fn canonical(base: &str) -> &str {
    match base {
        "cpp" => "c++",
        "csharp" => "c#",
        "golang" => "go",
        "js" | "node" | "nodejs" => "javascript",
        "py" | "python3" => "python",
        "objc" => "objective c",
        "fsharp" => "f#",
        "common-lisp" | "commonlisp" => "common lisp",
        other => other,
    }
}

/// POSTs the submission form. `turnstile_token` is included when the
/// form was challenged.
///
/// # Errors
///
/// Transport failures before the request could be sent.
pub fn post_submission(
    client: &Client,
    contest: &str,
    fields: &[(String, String)],
) -> Result<PostOutcome> {
    let url = format!("{ATCODER_BASE}/contests/{contest}/submit");
    let response = client.post_form(&url, fields)?;
    Ok(classify_post_response(&response))
}

/// `GET /contests/{contest}/submissions/me` → newest-first rows.
///
/// # Errors
///
/// Transport, HTTP, or parse failures.
pub fn my_submissions(client: &Client, contest: &str) -> Result<Vec<SubmissionRow>> {
    let url = format!("{ATCODER_BASE}/contests/{contest}/submissions/me");
    let response = client.get(&url)?;
    if response.status != 200 {
        return Err(AppError::env(format!(
            "cannot fetch submissions for `{contest}` (http {})",
            response.status
        )));
    }
    parse_my_submissions(&response.text())
}

/// `GET /contests/{contest}/submissions/me/status/json` for the given
/// submission ids.
///
/// # Errors
///
/// Transport, HTTP, or JSON failures.
pub fn submission_status(
    client: &Client,
    contest: &str,
    submission_ids: &[String],
) -> Result<StatusSnapshot> {
    let mut url =
        format!("{ATCODER_BASE}/contests/{contest}/submissions/me/status/json?reload=true");
    for id in submission_ids {
        url.push_str(&format!("&sids[]={id}"));
    }
    let response = client.get(&url)?;
    if response.status != 200 {
        return Err(AppError::env(format!(
            "cannot fetch submission status (http {})",
            response.status
        )));
    }
    let json: Value = serde_json::from_slice(&response.body)
        .map_err(|err| AppError::env(format!("cannot parse status/json: {err}")))?;
    let interval_ms = json.get("Interval").and_then(Value::as_u64).or_else(|| {
        json.get("Interval")
            .and_then(Value::as_i64)
            .and_then(|v| u64::try_from(v).ok())
    });
    let mut entries = Vec::new();
    if let Some(results) = json.get("Result").and_then(Value::as_object) {
        for (_, entry) in results {
            let detail = entry
                .get("Html")
                .and_then(Value::as_array)
                .and_then(|items| items.get(1))
                .and_then(Value::as_str)
                .map(str::to_owned);
            entries.push(StatusEntry {
                class: entry
                    .get("Html")
                    .map_or(StatusClass::Unknown, classify_status_html),
                detail,
            });
        }
    }
    Ok(StatusSnapshot {
        interval_ms,
        entries,
    })
}

/// One `status/json` entry.
#[derive(Debug)]
pub struct StatusEntry {
    /// Classified verdict state.
    pub class: StatusClass,
    /// Secondary payload once final, e.g. `"123 ms 456 KB"`.
    pub detail: Option<String>,
}

/// `status/json` snapshot.
#[derive(Debug)]
pub struct StatusSnapshot {
    /// Server-suggested poll interval; `None` when judging finished.
    pub interval_ms: Option<u64>,
    /// Per-submission entries.
    pub entries: Vec<StatusEntry>,
}

/// Liveness + account check: `GET /settings`.
///
/// # Errors
///
/// Transport, HTTP, or challenge failures.
pub fn check_session(client: &Client) -> Result<(AuthState, Option<String>)> {
    let (state, response) = client.check_session()?;
    let account =
        (state == AuthState::Authenticated).then(|| account_from_settings(&response.text()));
    Ok((state, account.flatten()))
}

#[cfg(test)]
#[path = "atcoder_tests.rs"]
mod tests;
