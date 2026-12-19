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
use crate::parse::submit::{PostOutcome, StatusClass};
use crate::state::{ProblemEntry, find_problem, load_state, require_project};
use crate::ui::{Ui, fmt_elapsed};

/// Judge polling cap.
const POLL_TIMEOUT: Duration = Duration::from_secs(600);
/// Turnstile mint wait.
const TURNSTILE_TIMEOUT: Duration = Duration::from_secs(90);
/// Grace period for an already-open atcoder.jp tab before the
/// `#ac-turnstile=` wake URL is opened.
const WAKE_GRACE: Duration = Duration::from_secs(3);

/// Runs `ac submit [problem] [--language PATTERN]`.
///
/// # Errors
///
/// Usage, auth, network, judge, or store failures.
pub fn run(problem: Option<&str>, language: &str, json: bool) -> Result<()> {
    let ui = Ui::detect(json);
    let started = Instant::now();
    let project = require_project()?;
    let state = load_state(&project)?;
    let (slug, entry) = select_problem(&state, problem)?;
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

    let spinner = ui.spinner("fetching submit form");
    let form = atcoder::submit_form(&client, &entry.contest, &entry.task)?;
    let lang = atcoder::resolve_language(&form, language)?;

    // Snapshot current submissions so the new id is identifiable.
    let before: HashSet<String> = atcoder::my_submissions(&client, &entry.contest)
        .map(|rows| rows.into_iter().map(|r| r.submission_id).collect())
        .unwrap_or_default();

    let mut fields = vec![
        ("csrf_token".to_owned(), form.csrf_token.clone()),
        ("data.TaskScreenName".to_owned(), entry.task.clone()),
        ("data.LanguageId".to_owned(), lang.id.clone()),
        ("sourceCode".to_owned(), source),
    ];

    let challenged = form.turnstile_sitekey.is_some();
    let route = if challenged {
        "Chrome extension (Turnstile) → ac CLI direct POST"
    } else {
        "ac CLI direct POST"
    }
    .to_owned();
    if let Some(sitekey) = form.turnstile_sitekey.clone() {
        if !json {
            eprintln!(
                "{}",
                ui.dim("submit route: Chrome extension mints the Turnstile token; ac posts the submission directly")
            );
        }
        let token = acquire_turnstile(&project, &entry, &sitekey, &spinner, ui)?;
        spinner.set_phase("posting submission");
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
    spinner.set_phase("locating submission");
    let submission_id = discover_submission(&client, &entry, &before)?;
    let (verdict, exec_ms) = poll_verdict(&client, &entry.contest, &submission_id, &spinner, ui)?;
    spinner.finish();

    let url = format!(
        "https://atcoder.jp/contests/{}/submissions/{}",
        entry.contest, submission_id
    );
    let value = json!({
        "submission_id": submission_id,
        "task": entry.task,
        "language": lang.name,
        "route": route,
        "verdict": verdict,
        "execution_time_ms": exec_ms,
        "elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "url": url,
    });
    emit(json, &value, || {
        println!(
            "{} {} as {}",
            ui.ok("submitted"),
            ui.cyan(&entry.task),
            lang.name
        );
        println!("{}", ui.dim(&format!("route: {route}")));
        let mut line = format!("verdict: {}", ui.verdict(&verdict));
        if let Some(ms) = exec_ms {
            line.push_str(&format!(" ({}ms)", ui.dim(&ms.to_string())));
        }
        line.push_str(&format!(" {}", ui.dim(&fmt_elapsed(started.elapsed()))));
        println!("{line}");
        println!("{}", ui.link(&url, &url));
    });
    Ok(())
}

/// Waits for the extension's Turnstile answer. Gives an already-open
/// atcoder.jp tab [`WAKE_GRACE`] to respond on its own, then wakes the
/// extension by opening (and printing) the `#ac-turnstile=` URL. A
/// failed `open_url` is not fatal — the URL stays visible for a manual
/// click while the bridge keeps waiting.
/// Runs the bridge + extension Turnstile exchange for `sitekey`.
fn acquire_turnstile(
    project: &crate::state::Project,
    entry: &ProblemEntry,
    sitekey: &str,
    spinner: &crate::ui::Spinner,
    ui: Ui,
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
    spinner.set_phase("waiting for Turnstile token (browser)");
    let extension_dir = project.ac_dir().join("browser-extension");
    await_turnstile(&bridge, &request_id, &wake_url, &extension_dir, ui)
}

fn await_turnstile(
    bridge: &Bridge,
    request_id: &str,
    wake_url: &str,
    extension_dir: &std::path::Path,
    ui: Ui,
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
            if ui.color() {
                eprintln!(
                    "{}",
                    ui.dim("opening the problem page to wake the MV3 extension for Turnstile — the submission itself is posted directly by ac; you can close that tab once authentication completes")
                );
                eprintln!("{}", ui.link(wake_url, wake_url));
            } else {
                eprintln!("waiting for the ac extension; if nothing happens, open:\n{wake_url}");
            }
            if let Err(err) = crate::browser::open_url(wake_url) {
                eprintln!(
                    "note: could not open a browser automatically ({err}); open the URL above manually"
                );
            }
        }
        if std::time::Instant::now() >= deadline {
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

/// Finds the submission id created by this POST: newest row not in
/// `before`, falling back to the newest row for the task.
fn discover_submission(
    client: &Client,
    entry: &ProblemEntry,
    before: &HashSet<String>,
) -> Result<String> {
    for _ in 0..10 {
        let rows = atcoder::my_submissions(client, &entry.contest)?;
        if let Some(row) = rows.iter().find(|r| !before.contains(&r.submission_id)) {
            return Ok(row.submission_id.clone());
        }
        if let Some(row) = rows
            .iter()
            .find(|r| r.task.as_deref() == Some(entry.task.as_str()))
        {
            return Ok(row.submission_id.clone());
        }
        std::thread::sleep(Duration::from_millis(1000));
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
    spinner: &crate::ui::Spinner,
    ui: Ui,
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
                    spinner.set_phase(format!(
                        "judging {} ({})",
                        ui.verdict("WJ"),
                        fmt_elapsed(started.elapsed())
                    ));
                }
                StatusClass::Unknown => {
                    spinner.set_phase(format!(
                        "checking judge status ({})",
                        fmt_elapsed(started.elapsed())
                    ));
                }
            }
        }
        if std::time::Instant::now() >= deadline {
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
