//! `atc submit`: POST the solution to `AtCoder` and poll the judge.

mod judge;

use std::fs;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::atcoder;
use crate::commands::emit;
use crate::error::{AppError, Result, io};
use crate::http::Client;
use crate::parse::submit::{PostOutcome, SubmitForm, classify_post_response};
use crate::state::WorkspaceRoot;
use crate::ui::{Ui, fmt_elapsed};
use crate::workspace::ProblemRef;
use crate::workspace::scope::{require_root, scope_here, select_problem};

/// Judge polling cap.
const POLL_TIMEOUT: Duration = Duration::from_secs(600);
/// Final outcome of [`submit_solution`].
#[derive(Debug)]
pub(crate) struct SubmitReport {
    /// The submitted problem.
    pub problem: ProblemRef,
    /// New submission id on `AtCoder`.
    pub submission_id: String,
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

/// Runs `atc submit [problem] [--language PATTERN]`.
///
/// # Errors
///
/// Usage, auth, network, judge, or store failures.
pub fn run(problem: Option<&str>, language: Option<&str>, json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let root = require_root()?;
    let scope = scope_here(&root)?;
    let started = Instant::now();
    let spinner = ui.spinner("fetching submit form");
    let report = submit_solution(
        &root,
        &scope,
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
        "contest": report.problem.contest(),
        "task": report.problem.task(),
        "label": report.problem.label,
        "submission_id": report.submission_id,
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
            ui.cyan(&report.problem.display()),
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
/// `phase` receives progress updates; `note` receives human-readable notices.
///
/// # Errors
///
/// Usage, auth, network, judge, Turnstile, or store failures.
pub(crate) fn submit_solution(
    root: &WorkspaceRoot,
    scope: &crate::workspace::Scope,
    problem: Option<&str>,
    language: Option<&str>,
    phase: &(dyn Fn(&str) + Sync),
    note: &(dyn Fn(&str) + Sync),
) -> Result<SubmitReport> {
    let problem_key = select_problem(scope, problem).ok().map(|p| p.key());
    // Best-effort: make `.atc/` run state reachable to the paired
    // extension while this command runs — in the shared core so CLI
    // and TUI submits (including Turnstile-free ones) hold the same
    // contract. Never fatal.
    crate::bridge::ensure_state(root);
    let writer = crate::activity::ActivityWriter::begin(root, "submit", problem_key.as_deref());
    let result = submit_solution_inner(
        root,
        scope,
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
        Ok(report) => {
            if let Err(err) = crate::activity::record_submit(root, &report.problem, report) {
                // Route through `note`, never stderr: TUI workers
                // share this core and a raw `eprintln!` would corrupt
                // the alternate-screen display (design §8.6).
                note(&format!("warning: could not record submit result: {err}"));
            }
        }
        Err(err) => writer.set_error(&err.to_string()),
    }
    writer.finish();
    result
}

/// Untracked submit body; see [`submit_solution`].
fn submit_solution_inner(
    root: &WorkspaceRoot,
    scope: &crate::workspace::Scope,
    problem: Option<&str>,
    language: Option<&str>,
    phase: &(dyn Fn(&str) + Sync),
    note: &(dyn Fn(&str) + Sync),
) -> Result<SubmitReport> {
    let started = Instant::now();
    let problem = select_problem(scope, problem).map_err(not_sent)?;
    // Boundary check before anything leaves the package: no linked
    // package/metadata/source/case entry may feed the POST body —
    // and the check runs before `Client` exists, so a violation can
    // never reach the network (design doc §5.6).
    problem.verify_files().map_err(not_sent)?;
    crate::commands::doctor::check_rust_override(&problem.package).map_err(not_sent)?;
    let source_path = problem.source_path();
    if !source_path.is_file() {
        return Err(AppError::usage(format!(
            "not sent: no solution file {}",
            source_path.display()
        )));
    }
    let source = fs::read_to_string(&source_path).map_err(|e| not_sent(io(&source_path, e)))?;
    let source_len = source.len();
    let config = crate::config::load_config(root);
    let language = language.unwrap_or(&config.language);
    if config.submit_require_pass {
        match crate::activity::read_results(root, problem.contest(), problem.task())
            .and_then(|r| r.test)
        {
            Some(test) if !test.all_pass => {
                note("warning: latest local test run did not pass (submit_require_pass)");
            }
            None => note("warning: no local test results on record"),
            _ => {}
        }
    }
    let client = Client::new(root.clone());
    client
        .ensure_authenticated()
        .map_err(|err| manual_recovery(&problem, err))?;

    phase("fetching submit form");
    let form = atcoder::submit_form(&client, problem.contest(), problem.task())
        .map_err(|err| manual_recovery(&problem, err))?;
    let lang = atcoder::resolve_language(&form, language).map_err(not_sent)?;
    require_direct_form(&problem, &form)?;

    let fields = vec![
        ("csrf_token".to_owned(), form.csrf_token.clone()),
        ("data.TaskScreenName".to_owned(), problem.task().to_owned()),
        ("data.LanguageId".to_owned(), lang.id.clone()),
        ("sourceCode".to_owned(), source),
    ];

    let route = "atc CLI direct POST".to_owned();
    crate::activity::publish_route(&route);

    // Serialize baseline → POST → id discovery per (contest, task)
    // so a concurrent CLI/TUI submit for the same task cannot
    // interleave and make either submission unprovable (#768). The
    // baseline is taken inside the lock, immediately before the
    // POST.
    let submit_lock =
        crate::state::lock_submit(root, problem.contest(), problem.task()).map_err(not_sent)?;
    phase("fetching submissions baseline");
    // The baseline is required: without it `discover_submission`
    // cannot prove which row is ours, so abort *before* the POST
    // rather than create an untracked submission.
    let before = judge::snapshot_submissions(&client, problem.contest()).map_err(not_sent)?;

    phase("posting submission");
    let endpoint = format!("https://atcoder.jp/contests/{}/submit", problem.contest());
    post_once(&client, &endpoint, &problem, &fields)?;
    phase("locating submission");
    let submission_id =
        judge::discover_submission(&client, &problem, &before, &lang.name, source_len)
            .map_err(|err| outcome_unknown(&problem, &err.to_string()))?;
    // The id is proven; publish it so the activity record (and the
    // `/state` projection) can bind the official verdict exactly.
    crate::activity::publish_submission_id(&submission_id);
    // The id is proven; verdict polling is unambiguous and may take
    // minutes, so the per-task lock is released first.
    drop(submit_lock);
    let (verdict, exec_ms) =
        judge::poll_verdict(&client, problem.contest(), &submission_id, phase).map_err(|err| {
            AppError::env(format!("submission {submission_id} sent; verdict unavailable ({err}); check your submissions"))
                .with_browser_url(judge::submissions_url(problem.contest()))
        })?;
    let url = format!(
        "https://atcoder.jp/contests/{}/submissions/{}",
        problem.contest(),
        submission_id
    );

    Ok(SubmitReport {
        problem,
        submission_id: submission_id.clone(),
        language: lang.name.clone(),
        route,
        verdict,
        exec_ms,
        url,
        elapsed: started.elapsed(),
    })
}

fn not_sent(err: AppError) -> AppError {
    err.context("not sent")
}

fn manual_recovery(problem: &ProblemRef, reason: AppError) -> AppError {
    AppError::usage(format!(
        "not sent: {reason}\nOpen the official problem form. Complete its authentication, confirm task {}, select Rust (browser selection unverified), and compare the source with {} before submitting yourself.",
        problem.task(),
        problem.source_path().display(),
    ))
    .with_browser_url(problem.url().to_owned())
}

fn require_direct_form(problem: &ProblemRef, form: &SubmitForm) -> Result<()> {
    if form.requires_browser {
        return Err(manual_recovery(
            problem,
            AppError::usage("the official form requires browser authentication (Turnstile)"),
        ));
    }
    Ok(())
}

fn outcome_unknown(problem: &ProblemRef, reason: &str) -> AppError {
    AppError::env(format!(
        "submit outcome unknown ({reason}); check your submissions before retrying"
    ))
    .with_browser_url(judge::submissions_url(problem.contest()))
}

fn post_once(
    client: &Client,
    endpoint: &str,
    problem: &ProblemRef,
    fields: &[(String, String)],
) -> Result<()> {
    let response = client
        .post_form(endpoint, fields)
        .map_err(|_| outcome_unknown(problem, "no classifiable POST response"))?;
    match classify_post_response(&response, problem.contest()) {
        PostOutcome::Accepted { .. } => Ok(()),
        PostOutcome::Rejected { reason } => Err(AppError::usage(format!(
            "AtCoder rejected the submission for {}: {reason}",
            problem.task()
        ))),
        PostOutcome::Unknown { reason } => Err(outcome_unknown(problem, &reason)),
    }
}

#[cfg(test)]
mod tests;
