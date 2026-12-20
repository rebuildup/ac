//! `ac submit`: POST the solution to `AtCoder` and poll the judge.

use std::collections::HashSet;
use std::fs;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::atcoder;
use crate::bridge::Bridge;
use crate::commands::emit;
use crate::error::{AppError, Result, io};
use crate::http::Client;
use crate::parse::submit::{PostOutcome, StatusClass, SubmissionRow};
use crate::state::{ProblemEntry, Project, find_problem, load_state, require_project};
use crate::ui::{Ui, fmt_elapsed};

/// Judge polling cap.
const POLL_TIMEOUT: Duration = Duration::from_secs(600);
/// Turnstile mint wait.
const TURNSTILE_TIMEOUT: Duration = Duration::from_secs(90);
/// Grace period for an already-open atcoder.jp tab before the
/// `#ac-turnstile=` wake URL is opened.
const WAKE_GRACE: Duration = Duration::from_secs(3);

/// Final outcome of [`submit_solution`].
#[derive(Debug)]
pub(crate) struct SubmitReport {
    /// Workspace slug of the submitted problem.
    pub slug: String,
    /// New submission id on `AtCoder`.
    pub submission_id: String,
    /// Task screen name.
    pub task: String,
    /// Language display name used.
    pub language: String,
    /// Submission route description.
    pub route: String,
    /// Judge verdict code (`AC`, `WJ`, …).
    pub verdict: String,
    /// Execution time reported by the judge, ms.
    pub exec_ms: Option<u64>,
    /// Submission page URL.
    pub url: String,
    /// Total wall-clock time.
    pub elapsed: Duration,
}

/// Runs `ac submit [problem] [--language PATTERN]`.
///
/// # Errors
///
/// Usage, auth, network, judge, or store failures.
pub fn run(problem: Option<&str>, language: Option<&str>, json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let project = require_project()?;
    let started = Instant::now();
    let spinner = ui.spinner("fetching submit form");
    let report = submit_solution(
        &project,
        problem,
        language,
        &|phase| spinner.set_phase(phase),
        &|note| {
            if !json {
                spinner.println(&ui.dim(note));
            }
        },
    )?;
    spinner.finish();

    let value = json!({
        "slug": report.slug,
        "submission_id": report.submission_id,
        "task": report.task,
        "language": report.language,
        "route": report.route,
        "verdict": report.verdict,
        "execution_time_ms": report.exec_ms,
        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "url": report.url,
    });
    emit(json, &value, || {
        println!(
            "{} {} as {}",
            ui.ok("submitted"),
            ui.cyan(&report.task),
            report.language
        );
        println!("{}", ui.dim(&format!("route: {}", report.route)));
        let mut line = format!("verdict: {}", ui.verdict(&report.verdict));
        if let Some(ms) = report.exec_ms {
            line.push_str(&format!(" ({}ms)", ui.dim(&ms.to_string())));
        }
        line.push_str(&format!(" {}", ui.dim(&fmt_elapsed(report.elapsed))));
        println!("{line}");
        println!("{}", ui.link(&report.url, &report.url));
    });
    Ok(())
}

/// Core submit logic shared by the CLI and the TUI worker.
///
/// `phase` receives progress text (`waiting for Turnstile token`),
/// `note` human-readable notices (route explanation, the
/// `#ac-turnstile=` wake URL). Both may run on the calling thread;
/// `phase` may also be invoked from scoped worker threads inside the
/// parallel fetch paths, so it must be `Sync`.
///
/// # Errors
///
/// Usage, auth, network, judge, Turnstile, or store failures.
pub(crate) fn submit_solution(
    project: &Project,
    problem: Option<&str>,
    language: Option<&str>,
    phase: &(dyn Fn(&str) + Sync),
    note: &(dyn Fn(&str) + Sync),
) -> Result<SubmitReport> {
    let slug = load_state(project)
        .ok()
        .and_then(|state| select_problem(&state, problem).ok())
        .map(|(slug, _)| slug);
    let writer = crate::activity::ActivityWriter::begin(project, "submit", slug.as_deref());
    let result = submit_solution_inner(
        project,
        problem,
        language,
        &|text| {
            writer.phase(text);
            phase(text);
        },
        &|text| {
            writer.notice(text);
            note(text);
        },
    );
    match &result {
        Ok(report) => crate::activity::record_submit(project, &report.slug, report),
        Err(err) => writer.set_error(&err.to_string()),
    }
    writer.finish();
    result
}

/// Untracked submit body; see [`submit_solution`].
fn submit_solution_inner(
    project: &Project,
    problem: Option<&str>,
    language: Option<&str>,
    phase: &(dyn Fn(&str) + Sync),
    note: &(dyn Fn(&str) + Sync),
) -> Result<SubmitReport> {
    let started = Instant::now();
    let state = load_state(project)?;
    let (slug, entry) = select_problem(&state, problem)?;
    let config = crate::config::load_config(project);
    let language = language.unwrap_or(&config.language);
    if config.submit_require_pass {
        match crate::activity::read_results(project, &slug).and_then(|r| r.test) {
            Some(test) if !test.all_pass => {
                note("warning: latest local test run did not pass (submit_require_pass)");
            }
            None => note("warning: no local test results on record"),
            _ => {}
        }
    }
    let client = Client::new(project.clone());
    client.ensure_authenticated()?;

    let source_path = project.src_bin_dir().join(format!("{slug}.rs"));
    if !source_path.is_file() {
        return Err(AppError::usage(format!(
            "no solution file {}",
            source_path.display()
        )));
    }
    let source = fs::read_to_string(&source_path).map_err(|e| io(&source_path, e))?;

    phase("fetching submit form");
    let form = atcoder::submit_form(&client, &entry.contest, &entry.task)?;
    let lang = atcoder::resolve_language(&form, language)?;

    // Snapshot current submissions so the new id is identifiable.
    // This baseline is required: without it `discover_submission`
    // cannot prove which row is ours, so abort *before* the POST
    // rather than create an untracked submission.
    let before = snapshot_submissions(&client, &entry.contest)?;

    let mut fields = vec![
        ("csrf_token".to_owned(), form.csrf_token.clone()),
        ("data.TaskScreenName".to_owned(), entry.task.clone()),
        ("data.LanguageId".to_owned(), lang.id.clone()),
        ("sourceCode".to_owned(), source),
    ];

    let route = if form.turnstile_sitekey.is_some() {
        "Chrome extension (Turnstile) → ac CLI direct POST"
    } else {
        "ac CLI direct POST"
    }
    .to_owned();
    crate::activity::publish_route(&route);
    if let Some(sitekey) = form.turnstile_sitekey.clone() {
        note(
            "submit route: Chrome extension mints the Turnstile token; ac posts the submission directly",
        );
        let token = acquire_turnstile(project, &entry, &sitekey, phase, note)?;
        phase("posting submission");
        fields.push(("cf-turnstile-response".to_owned(), token));
    }

    let outcome = atcoder::post_submission(&client, &entry.contest, &fields)?;
    match outcome {
        PostOutcome::Rejected { reason } => {
            return Err(AppError::usage(format!(
                "AtCoder rejected the submission for {}: {reason}",
                entry.task
            )));
        }
        PostOutcome::Unknown { reason } => {
            return Err(AppError::env(format!(
                "submit outcome unknown ({reason}); check https://atcoder.jp/contests/{}/submissions/me",
                entry.contest
            )));
        }
        PostOutcome::Accepted { .. } => {}
    }
    phase("locating submission");
    let submission_id = discover_submission(&client, &entry, &before)?;
    let (verdict, exec_ms) = poll_verdict(&client, &entry.contest, &submission_id, phase)?;

    Ok(SubmitReport {
        slug: slug.clone(),
        submission_id: submission_id.clone(),
        task: entry.task.clone(),
        language: lang.name.clone(),
        route,
        verdict,
        exec_ms,
        url: format!(
            "https://atcoder.jp/contests/{}/submissions/{}",
            entry.contest, submission_id
        ),
        elapsed: started.elapsed(),
    })
}

/// Runs the bridge + extension Turnstile exchange for `sitekey`.
fn acquire_turnstile(
    project: &Project,
    entry: &ProblemEntry,
    sitekey: &str,
    phase: &(dyn Fn(&str) + Sync),
    note: &(dyn Fn(&str) + Sync),
) -> Result<String> {
    let bridge = Bridge::start(project)?;
    let request_id = bridge.request_turnstile(sitekey)?;
    let problem_url = format!(
        "https://atcoder.jp/contests/{}/tasks/{}",
        entry.contest, entry.task
    );
    let wake_url = format!(
        "{problem_url}#{}",
        crate::browser::turnstile_fragment(bridge.info().port, &bridge.info().service_token)
    );
    phase("waiting for Turnstile token (browser)");
    let extension_dir = project.ac_dir().join("browser-extension");
    await_turnstile(&bridge, &request_id, &wake_url, &extension_dir, note)
}

/// Waits for the extension's Turnstile answer. Gives an already-open
/// atcoder.jp tab [`WAKE_GRACE`] to respond on its own, then wakes the
/// extension by opening (and reporting) the `#ac-turnstile=` URL. A
/// failed `open_url` is not fatal — the URL stays visible for a manual
/// click while the bridge keeps waiting.
fn await_turnstile(
    bridge: &Bridge,
    request_id: &str,
    wake_url: &str,
    extension_dir: &std::path::Path,
    note: &(dyn Fn(&str) + Sync),
) -> Result<String> {
    let started = Instant::now();
    let deadline = started + TURNSTILE_TIMEOUT;
    let mut woken = false;
    loop {
        if let Some(result) = bridge.take_turnstile(request_id) {
            return result.map_err(AppError::env);
        }
        if !woken && started.elapsed() >= WAKE_GRACE {
            woken = true;
            note(&format!(
                "opening the problem page to wake the MV3 extension for Turnstile — the submission itself is posted directly by ac; you can close that tab once authentication completes\n{wake_url}"
            ));
            if let Err(err) = crate::browser::open_url(wake_url) {
                note(&format!(
                    "could not open a browser automatically ({err}); open the URL above manually"
                ));
            }
        }
        if Instant::now() >= deadline {
            return Err(AppError::env(format!(
                "timed out waiting for the browser Turnstile token; the ac extension must be loaded (chrome://extensions → Load unpacked → {}) and an atcoder.jp tab open\nif the extension is installed, open this URL in that browser and retry:\n{wake_url}",
                extension_dir.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn select_problem(
    state: &crate::state::WorkspaceState,
    problem: Option<&str>,
) -> Result<(String, ProblemEntry)> {
    if let Some(selector) = problem {
        let (slug, entry) = find_problem(state, selector)
            .ok_or_else(|| AppError::usage(format!("no joined problem matches `{selector}`")))?;
        Ok((slug.to_owned(), entry.clone()))
    } else {
        if state.problems.len() == 1 {
            let (slug, entry) = state.problems.iter().next().expect("one problem");
            return Ok((slug.clone(), entry.clone()));
        }
        Err(AppError::usage(format!(
            "specify a problem ({} joined)",
            state.problems.len()
        )))
    }
}

/// Fetches `submissions/me` ids with a small retry budget. Called
/// before the submit POST; a persistent failure aborts the submit so
/// the new submission never goes untracked.
fn snapshot_submissions(client: &Client, contest: &str) -> Result<HashSet<String>> {
    let mut last_err = None;
    for _ in 0..3 {
        match atcoder::my_submissions(client, contest) {
            Ok(rows) => return Ok(rows.into_iter().map(|r| r.submission_id).collect()),
            Err(err) => last_err = Some(err),
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(last_err.unwrap_or_else(|| AppError::env("submissions snapshot failed")))
}

/// Picks the submission created by this POST from `submissions/me`
/// rows: only ids absent from the pre-POST `before` snapshot can be
/// ours. Same-task rows win; a row whose task link failed to parse
/// is accepted as a fallback since it is still provably new.
fn pick_new_submission<'a>(
    rows: &'a [SubmissionRow],
    before: &HashSet<String>,
    task: &str,
) -> Option<&'a str> {
    let mut untyped = None;
    for row in rows {
        if before.contains(&row.submission_id) {
            continue;
        }
        match row.task.as_deref() {
            Some(t) if t == task => return Some(row.submission_id.as_str()),
            None if untyped.is_none() => untyped = Some(row.submission_id.as_str()),
            _ => {}
        }
    }
    untyped
}

/// Finds the submission id created by this POST among `submissions/me`
/// rows, retrying transient fetch failures inside the poll window.
fn discover_submission(
    client: &Client,
    entry: &ProblemEntry,
    before: &HashSet<String>,
) -> Result<String> {
    for _ in 0..10 {
        let Ok(rows) = atcoder::my_submissions(client, &entry.contest) else {
            std::thread::sleep(Duration::from_secs(1));
            continue;
        };
        if let Some(id) = pick_new_submission(&rows, before, &entry.task) {
            return Ok(id.to_owned());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err(AppError::env(
        "submission accepted but the new submission id was not found; check submissions/me",
    ))
}

/// Polls `status/json` until a terminal verdict or timeout. Returns
/// the verdict code and the execution time in ms when reported.
fn poll_verdict(
    client: &Client,
    contest: &str,
    submission_id: &str,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<(String, Option<u64>)> {
    let started = Instant::now();
    let deadline = started + POLL_TIMEOUT;
    let mut interval = Duration::from_secs(2);
    loop {
        let snapshot = atcoder::submission_status(client, contest, &[submission_id.to_owned()])?;
        if let Some(ms) = snapshot.interval_ms {
            interval = Duration::from_millis(ms.max(500));
        }
        for entry in &snapshot.entries {
            match &entry.class {
                StatusClass::Final(code) => {
                    return Ok((code.clone(), exec_time_ms(entry.detail.as_deref())));
                }
                StatusClass::Judging => {
                    phase("judging WJ");
                }
                StatusClass::Unknown => {
                    phase("checking judge status");
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(AppError::env(format!(
                "judge result timed out for submission {submission_id}; check https://atcoder.jp/contests/{contest}/submissions/{submission_id}"
            )));
        }
        std::thread::sleep(interval);
    }
}

/// Extracts `N` from a `"N ms …"` detail payload.
fn exec_time_ms(detail: Option<&str>) -> Option<u64> {
    let detail = detail?;
    let (num, _) = detail.split_once(" ms")?;
    num.trim().parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, task: Option<&str>) -> SubmissionRow {
        SubmissionRow {
            submission_id: id.to_owned(),
            task: task.map(str::to_owned),
        }
    }

    #[test]
    fn pick_new_submission_rejects_preexisting_same_task_row() {
        // Regression for #666: the old fallback returned the newest
        // same-task row even when it was already in `before`, so an
        // unreflected POST reported the previous submission's verdict.
        let rows = vec![row("100", Some("abc351_a")), row("99", Some("abc351_a"))];
        let before: HashSet<String> = ["100".to_owned(), "99".to_owned()].into_iter().collect();
        assert_eq!(pick_new_submission(&rows, &before, "abc351_a"), None);
    }

    #[test]
    fn pick_new_submission_prefers_same_task_new_row() {
        let rows = vec![row("101", Some("abc351_b")), row("100", Some("abc351_a"))];
        let before: HashSet<String> = ["99".to_owned()].into_iter().collect();
        assert_eq!(pick_new_submission(&rows, &before, "abc351_a"), Some("100"));
    }

    #[test]
    fn pick_new_submission_accepts_untyped_new_row() {
        let rows = vec![row("101", None)];
        let before = HashSet::new();
        assert_eq!(pick_new_submission(&rows, &before, "abc351_a"), Some("101"));
    }

    #[test]
    fn pick_new_submission_ignores_other_task_rows() {
        let rows = vec![row("101", Some("abc351_b"))];
        let before = HashSet::new();
        assert_eq!(pick_new_submission(&rows, &before, "abc351_a"), None);
    }
}
