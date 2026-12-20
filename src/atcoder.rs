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
            "contest `{contest}` page has no csrf_token; run `ac login` and retry"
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
    let query_norm = normalize(query);
    if query_norm.is_empty() {
        return Err(AppError::usage(format!(
            "empty language pattern for `{query}`"
        )));
    }
    let mut exact = Vec::new();
    let mut partial = Vec::new();
    for option in &form.languages {
        let name_norm = normalize(&option.name);
        if name_norm == query_norm {
            exact.push(option);
        } else if name_norm.contains(&query_norm) || query_norm.contains(&name_norm) {
            partial.push(option);
        }
    }
    let chosen = if exact.len() == 1 {
        exact[0]
    } else if exact.len() > 1 {
        return Err(AppError::usage(format!(
            "language `{query}` is ambiguous: {}",
            exact
                .iter()
                .map(|o| o.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    } else if partial.len() == 1 {
        partial[0]
    } else if partial.is_empty() {
        return Err(AppError::usage(format!(
            "no language option matches `{query}`"
        )));
    } else {
        return Err(AppError::usage(format!(
            "language `{query}` is ambiguous: {}",
            partial
                .iter()
                .map(|o| o.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    };
    Ok(chosen)
}

fn normalize(value: &str) -> String {
    value
        .split('(')
        .next()
        .unwrap_or(value)
        .trim()
        .to_lowercase()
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
