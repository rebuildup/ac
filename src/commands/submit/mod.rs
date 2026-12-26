//! `atc submit`: POST the solution to `AtCoder` and poll the judge.

mod judge;
mod preflight;

#[cfg(test)]
pub(crate) use preflight::plan_for_fixture;
pub(crate) use preflight::{SubmitPlan, TOOLCHAIN_STATUS, prepare_confirmation};

use std::time::{Duration, Instant};

use serde_json::json;

use crate::atcoder;
use crate::commands::emit;
use crate::error::{AppError, Result};
use crate::http::Client;
use crate::parse::submit::{LanguageOption, PostOutcome, SubmitForm, classify_post_response};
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
        None,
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
    confirmed: Option<&SubmitPlan>,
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
        confirmed,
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
    confirmed: Option<&SubmitPlan>,
    phase: &(dyn Fn(&str) + Sync),
    note: &(dyn Fn(&str) + Sync),
) -> Result<SubmitReport> {
    let started = Instant::now();
    let problem = select_problem(scope, problem).map_err(not_sent)?;
    let config = crate::config::load_config(root);
    let requested = language.unwrap_or(&config.language);
    atcoder::validate_rust_request(requested).map_err(not_sent)?;
    let source = preflight::read_source(&problem)?;
    if let Some(confirmed) = confirmed {
        confirmed.check_source(&problem, &source)?;
    }
    let client = Client::new(root.clone());
    phase("fetching submit form");
    let form = preflight::fetch_form(&client, &problem)?;
    let plan = preflight::plan_for_form(
        root,
        problem,
        source,
        requested,
        &form,
        config.submit_require_pass,
    )?;
    if let Some(confirmed) = confirmed {
        confirmed.check_language(&plan.language)?;
    }
    let problem = &plan.problem;
    note(&plan.description());
    require_direct_form(problem, &form, Some(&plan.language))?;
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

    if plan.warn_on_test {
        let current = plan.current_test_status(root);
        if !current.passed() {
            if confirmed.is_some_and(|confirmed| confirmed.test.passed()) {
                return Err(not_sent(AppError::usage(format!(
                    "local test status changed ({}); reopen submit to review it",
                    current.text()
                ))));
            }
            note(&format!(
                "warning: {} (submit_require_pass)",
                current.text()
            ));
        }
    }
    phase("posting submission");
    let endpoint = format!("https://atcoder.jp/contests/{}/submit", problem.contest());
    post_plan(&client, &endpoint, &plan, form.csrf_token)?;
    phase("locating submission");
    let submission_id = judge::discover_submission(
        &client,
        problem,
        &before,
        &plan.language.name,
        plan.source_len(),
    )
    .map_err(|err| outcome_unknown(problem, &err.to_string()))?;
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
        problem: plan.problem,
        submission_id,
        language: plan.language.name,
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

fn manual_recovery(
    problem: &ProblemRef,
    reason: AppError,
    verified_language: Option<&LanguageOption>,
) -> AppError {
    let language = verified_language.map_or_else(
        || "Rust".to_owned(),
        |language| format!("{} (ID {})", language.name, language.id),
    );
    AppError::usage(format!(
        "not sent: {reason}\nOpen the official form for {}. Complete authentication, select {language} (browser selection unverified), then paste and verify the contents of {} before clicking Submit yourself.",
        problem.key(),
        problem.source_path().display(),
    ))
    .with_browser_url(problem.url().to_owned())
}

fn require_direct_form(
    problem: &ProblemRef,
    form: &SubmitForm,
    language: Option<&LanguageOption>,
) -> Result<()> {
    if form.requires_browser {
        return Err(manual_recovery(
            problem,
            AppError::usage("the official form requires browser authentication (Turnstile)"),
            language,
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

fn post_plan(client: &Client, endpoint: &str, plan: &SubmitPlan, csrf: String) -> Result<()> {
    plan.verify_source()?;
    post_once(client, endpoint, &plan.problem, &plan.fields(csrf))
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
