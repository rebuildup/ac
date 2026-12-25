//! `atc submit`: POST the solution to `AtCoder` and poll the judge.

mod judge;

use std::fs;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::atcoder;
use crate::bridge::Bridge;
use crate::commands::emit;
use crate::error::{AppError, Result, io};
use crate::http::Client;
use crate::parse::submit::PostOutcome;
use crate::state::WorkspaceRoot;
use crate::ui::{Ui, fmt_elapsed};
use crate::workspace::ProblemRef;
use crate::workspace::scope::{require_root, scope_here, select_problem};

/// Judge polling cap.
const POLL_TIMEOUT: Duration = Duration::from_secs(600);
/// Turnstile mint wait.
const TURNSTILE_TIMEOUT: Duration = Duration::from_secs(90);
/// Grace period for an already-open atcoder.jp tab before the
/// `#atc-turnstile=` wake URL is opened.
const WAKE_GRACE: Duration = Duration::from_secs(3);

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
/// `phase` receives progress text (`waiting for Turnstile token`),
/// `note` human-readable notices (route explanation, the
/// `#atc-turnstile=` wake URL). Both may run on the calling thread;
/// `phase` may also be invoked from scoped worker threads inside the
/// parallel fetch paths, so it must be `Sync`.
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
    let problem = select_problem(scope, problem)?;
    // Boundary check before anything leaves the package: no linked
    // package/metadata/source/case entry may feed the POST body —
    // and the check runs before `Client` exists, so a violation can
    // never reach the network (design doc §5.6).
    problem.verify_files()?;
    let source_path = problem.source_path();
    if !source_path.is_file() {
        return Err(AppError::usage(format!(
            "no solution file {}",
            source_path.display()
        )));
    }
    let source = fs::read_to_string(&source_path).map_err(|e| io(&source_path, e))?;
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
    client.ensure_authenticated()?;

    phase("fetching submit form");
    let form = atcoder::submit_form(&client, problem.contest(), problem.task())?;
    let lang = atcoder::resolve_language(&form, language)?;

    let mut fields = vec![
        ("csrf_token".to_owned(), form.csrf_token.clone()),
        ("data.TaskScreenName".to_owned(), problem.task().to_owned()),
        ("data.LanguageId".to_owned(), lang.id.clone()),
        ("sourceCode".to_owned(), source),
    ];

    let route = if form.turnstile_sitekey.is_some() {
        "Chrome extension (Turnstile) → atc CLI direct POST"
    } else {
        "atc CLI direct POST"
    }
    .to_owned();
    crate::activity::publish_route(&route);
    if let Some(sitekey) = form.turnstile_sitekey.clone() {
        note(
            "submit route: Chrome extension mints the Turnstile token; atc posts the submission directly",
        );
        let token = acquire_turnstile(root, &problem, &sitekey, phase, note)?;
        fields.push(("cf-turnstile-response".to_owned(), token));
    }

    // Serialize baseline → POST → id discovery per (contest, task)
    // so a concurrent CLI/TUI submit for the same task cannot
    // interleave and make either submission unprovable (#768). The
    // baseline is taken inside the lock, immediately before the
    // POST; the Turnstile wait above deliberately stays outside it.
    let submit_lock = crate::state::lock_submit(root, problem.contest(), problem.task())?;
    phase("fetching submissions baseline");
    // The baseline is required: without it `discover_submission`
    // cannot prove which row is ours, so abort *before* the POST
    // rather than create an untracked submission.
    let before = judge::snapshot_submissions(&client, problem.contest())?;

    phase("posting submission");
    let outcome = atcoder::post_submission(&client, problem.contest(), &fields)?;
    match outcome {
        PostOutcome::Rejected { reason } => {
            return Err(AppError::usage(format!(
                "AtCoder rejected the submission for {}: {reason}",
                problem.task()
            )));
        }
        PostOutcome::Unknown { reason } => {
            return Err(AppError::env(format!(
                "submit outcome unknown ({reason}); check {}",
                judge::submissions_url(problem.contest())
            )));
        }
        PostOutcome::Accepted { .. } => {}
    }
    phase("locating submission");
    let submission_id =
        judge::discover_submission(&client, &problem, &before, &lang.name, source_len)?;
    // The id is proven; publish it so the activity record (and the
    // `/state` projection) can bind the official verdict exactly.
    crate::activity::publish_submission_id(&submission_id);
    // The id is proven; verdict polling is unambiguous and may take
    // minutes, so the per-task lock is released first.
    drop(submit_lock);
    let (verdict, exec_ms) =
        judge::poll_verdict(&client, problem.contest(), &submission_id, phase)?;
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

/// Runs the bridge + extension Turnstile exchange for `sitekey`.
///
/// The bridge slot comes from [`crate::bridge::ensure`]: an
/// in-process bridge uses the shared-memory job maps; a bridge owned
/// by another `atc` process (e.g. a resident TUI) is driven through
/// the authenticated `/auth/turnstile/*` relay endpoints, so neither
/// process steals `bridge.json` or the other's auth path.
fn acquire_turnstile(
    root: &WorkspaceRoot,
    problem: &ProblemRef,
    sitekey: &str,
    phase: &(dyn Fn(&str) + Sync),
    note: &(dyn Fn(&str) + Sync),
) -> Result<String> {
    let slot = crate::bridge::ensure(root)?;
    let problem_url = problem.url().to_owned();
    let extension_dir = root.atc_dir().join("browser-extension");
    if let Some(bridge) = slot.owned() {
        let request_id = bridge.request_turnstile(sitekey)?;
        let wake_url = format!(
            "{problem_url}#{}",
            crate::browser::turnstile_fragment(
                bridge.info().port,
                &bridge.info().service_token,
                &bridge.info().state_token,
            )
        );
        phase("waiting for Turnstile token (browser)");
        await_turnstile(bridge, &request_id, &wake_url, &extension_dir, note)
    } else {
        let info = slot.info().clone();
        let request_id = info.turnstile_request_remote(sitekey)?;
        let wake_url = format!(
            "{problem_url}#{}",
            crate::browser::turnstile_fragment(info.port, &info.service_token, &info.state_token,)
        );
        phase("waiting for Turnstile token (browser)");
        await_turnstile_remote(&info, &request_id, &wake_url, &extension_dir, note)
    }
}

/// Waits for the extension's Turnstile answer. Gives an already-open
/// atcoder.jp tab [`WAKE_GRACE`] to respond on its own, then wakes the
/// extension by opening (and reporting) the `#atc-turnstile=` URL. A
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
                "opening the problem page to wake the MV3 extension for Turnstile — the submission itself is posted directly by atc; you can close that tab once authentication completes\n{wake_url}"
            ));
            if let Err(err) = crate::browser::open_url(wake_url) {
                note(&format!(
                    "could not open a browser automatically ({err}); open the URL above manually"
                ));
            }
        }
        if Instant::now() >= deadline {
            // Do not leave a mint request for a dead waiter: the
            // extension would otherwise service it and open an
            // AtCoder tab nobody consumes.
            bridge.cancel_turnstile(request_id);
            return Err(AppError::env(format!(
                "timed out waiting for the browser Turnstile token; the atc extension must be loaded (chrome://extensions → Load unpacked → {}) and an atcoder.jp tab open\nif the extension is installed, open this URL in that browser and retry:\n{wake_url}",
                extension_dir.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Remote variant of [`await_turnstile`]: identical wake/timeout
/// semantics, but polls the owning process's bridge over the
/// authenticated `/auth/turnstile/await` long-poll instead of the
/// in-process job map.
fn await_turnstile_remote(
    info: &crate::state::BridgeInfo,
    request_id: &str,
    wake_url: &str,
    extension_dir: &std::path::Path,
    note: &(dyn Fn(&str) + Sync),
) -> Result<String> {
    let started = Instant::now();
    let deadline = started + TURNSTILE_TIMEOUT;
    let mut woken = false;
    loop {
        match info.turnstile_await_remote(request_id, Duration::from_secs(2))? {
            Some(Ok(token)) => return Ok(token),
            Some(Err(error)) => return Err(AppError::env(error)),
            None => {}
        }
        if !woken && started.elapsed() >= WAKE_GRACE {
            woken = true;
            note(&format!(
                "opening the problem page to wake the MV3 extension for Turnstile — the submission itself is posted directly by atc; you can close that tab once authentication completes\n{wake_url}"
            ));
            if let Err(err) = crate::browser::open_url(wake_url) {
                note(&format!(
                    "could not open a browser automatically ({err}); open the URL above manually"
                ));
            }
        }
        if Instant::now() >= deadline {
            info.turnstile_cancel_remote(request_id);
            return Err(AppError::env(format!(
                "timed out waiting for the browser Turnstile token; the atc extension must be loaded (chrome://extensions → Load unpacked → {}) and an atcoder.jp tab open\nif the extension is installed, open this URL in that browser and retry:\n{wake_url}",
                extension_dir.display()
            )));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests;
