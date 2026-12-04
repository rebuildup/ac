//! Pure view-model builders for the TUI: daemon JSON in, display rows
//! and text lines out. No terminal or IPC types appear here so the
//! mapping stays unit-testable; `ui.rs` renders the results.
//!
//! Field names mirror the human renderers in `crate::cli` — both read
//! the same daemon documents, so the TUI shows the same contract the
//! CLI prints.

use std::fmt::Write as _;

use serde_json::Value;

use crate::bound_display::{self, BoundLine};

fn str_of(value: &Value) -> String {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .map_or_else(|| "-".to_string(), str::to_string)
}

fn i64_str(value: &Value) -> String {
    value
        .as_i64()
        .map_or_else(|| "-".to_string(), |n| n.to_string())
}

fn u64_str(value: &Value) -> String {
    value
        .as_u64()
        .map_or_else(|| "-".to_string(), |n| n.to_string())
}

fn f64_str(value: &Value, digits: usize) -> String {
    value
        .as_f64()
        .map_or_else(|| "-".to_string(), |v| format!("{v:.digits$}"))
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// `session.list` → table rows `[id, kind, phase, contest, workspace]`.
pub(crate) fn session_rows(list: &Value) -> Vec<Vec<String>> {
    array(&list["sessions"])
        .iter()
        .map(|s| {
            vec![
                str_of(&s["id"]),
                str_of(&s["kind"]),
                str_of(&s["phase"]),
                s["contest"]["slug"]
                    .as_str()
                    .map_or_else(|| "-".to_string(), str::to_string),
                s["workspace_root"].as_str().unwrap_or("-").to_string(),
            ]
        })
        .collect()
}

/// Case-insensitive substring match of `filter` against a contest
/// entry's slug and display name; an empty filter matches everything.
pub(crate) fn contest_matches(entry: &Value, filter: &str) -> bool {
    let query = filter.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    ["id", "name"].iter().any(|field| {
        entry[*field]
            .as_str()
            .is_some_and(|text| text.to_lowercase().contains(&query))
    })
}

/// `contest.list` → table rows `[id, name, starts, duration, rated]`,
/// restricted to entries matching `filter`.
pub(crate) fn contest_rows_filtered(list: &Value, filter: &str) -> Vec<Vec<String>> {
    array(&list["contests"])
        .iter()
        .filter(|c| contest_matches(c, filter))
        .map(|c| {
            vec![
                str_of(&c["id"]),
                str_of(&c["name"]),
                c["starts_at"]
                    .as_str()
                    .map_or_else(|| "-".to_string(), str::to_string),
                c["duration"]
                    .as_str()
                    .map_or_else(|| "-".to_string(), str::to_string),
                c["rated_range"]
                    .as_str()
                    .map_or_else(|| "-".to_string(), str::to_string),
            ]
        })
        .collect()
}

/// Home launcher action labels, in row order (matches
/// [`super::home_action`]).
pub(crate) fn home_action_rows(sessions: usize) -> Vec<String> {
    vec![
        "find a contest…".to_string(),
        "enter contest URL or slug…".to_string(),
        if sessions > 0 {
            format!("resume a session ({sessions})")
        } else {
            "resume a session…".to_string()
        },
        "status & sign-in…".to_string(),
        "heuristic experiments…".to_string(),
        "heuristic contest (AHC)…".to_string(),
    ]
}

/// Home guidance lines: session state, daemon reachability, sign-in
/// state, and the suggested next action (ADR-0012 D-1).
pub(crate) fn home_lines(
    state: &super::Load,
    sessions: usize,
    auth: Option<&Value>,
    daemon_up: bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(if daemon_up {
        "daemon        up".to_string()
    } else {
        "daemon        unreachable — reconnecting automatically; \
         contest features need it"
            .to_string()
    });
    match state {
        super::Load::Loading => lines.push("sessions      checking…".to_string()),
        super::Load::Failed(err) => {
            lines.push(format!("sessions      unavailable: {err}"));
        }
        super::Load::Ready => lines.push(if sessions == 0 {
            "sessions      none yet — this looks like a first run".to_string()
        } else {
            format!("sessions      {sessions} in progress — resume anytime")
        }),
    }
    match auth {
        None => lines.push("sign-in       checking…".to_string()),
        Some(auth) => {
            let state = auth["state"].as_str().unwrap_or("unknown");
            let stored = auth["stored"].as_bool().unwrap_or(false);
            let live_ok = auth["live"]["ok"].as_bool() == Some(true);
            let account = auth["account"].as_str();
            let reauth = auth["reauth"].as_str().unwrap_or("");
            if state == "authenticated" && live_ok {
                lines.push(format!(
                    "sign-in       {} (authenticated)",
                    account.unwrap_or("?")
                ));
            } else if state == "authenticated" || (stored && state != "anonymous") {
                // Stored credentials whose live check failed — the
                // session likely expired.
                lines.push(format!(
                    "sign-in       {} — session check failed{}",
                    state,
                    account.map_or_else(String::new, |a| format!(" ({a})"))
                ));
                if !reauth.is_empty() {
                    lines.push(format!("reauth        {reauth}"));
                }
            } else {
                lines.push("sign-in       anonymous".to_string());
                lines.push(
                    "             practice/virtual join and public fetches work without sign-in"
                        .to_string(),
                );
                lines.push(
                    "             official entry needs sign-in — press i on the status screen \
                     or when a join asks"
                        .to_string(),
                );
            }
        }
    }
    lines.push(String::new());
    if !daemon_up {
        lines.push(
            "next         wait for the daemon — reconnect is automatic; \
             `ac daemon status` shows details"
                .to_string(),
        );
    } else if matches!(state, super::Load::Ready) && sessions == 0 {
        lines.push("next         choose 'find a contest' below to start".to_string());
    } else {
        lines.push("next         resume a session (r) or start a new contest (c)".to_string());
    }
    lines
}

/// `contest.show` → key/value lines for the detail pane.
pub(crate) fn contest_detail_lines(show: &Value) -> Vec<String> {
    if let Some(error) = show["_error"].as_str() {
        return vec![format!("error: {error}")];
    }
    let mut lines = vec![format!("slug        {}", str_of(&show["slug"]))];
    for (key, field) in [
        ("title", "title"),
        ("duration", "duration"),
        ("rated_range", "rated_range"),
    ] {
        lines.push(format!("{key:<11} {}", str_of(&show[field])));
    }
    lines.push(format!(
        "registerable {}",
        show["registerable"].as_bool().unwrap_or(false)
    ));
    let divisions = array(&show["rules"]["divisions"])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    lines.push(format!(
        "divisions   {}",
        if divisions.is_empty() {
            "-".to_string()
        } else {
            divisions
        }
    ));
    lines.push(format!(
        "long_term   {}",
        show["rules"]["long_term"].as_bool().unwrap_or(false)
    ));
    if let Some(period) = show["period"].as_object() {
        lines.push(format!(
            "period      {} → {} (unix)",
            str_of(&period["starts_at"]),
            str_of(&period["ends_at"])
        ));
    }
    lines
}

/// `problem.list` → table rows `[task, name, dir, time, memory]`.
pub(crate) fn problem_rows(list: &Value) -> Vec<Vec<String>> {
    array(&list["problems"])
        .iter()
        .map(|p| {
            vec![
                str_of(&p["task"]),
                str_of(&p["name"]),
                str_of(&p["dir"]),
                str_of(&p["time_limit"]),
                str_of(&p["memory_limit"]),
            ]
        })
        .collect()
}

/// One display line of the statement screen. The variant tells
/// `ui.rs` which style to apply; [`StmtLine::text`] (test-only) yields
/// the plain content.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StmtLine {
    /// `key         value` metadata row (problem header, lang, note).
    Meta(String),
    /// `== title ==` section heading.
    Section(String),
    /// `Sample Input N` / `Sample Output N` block label.
    SampleLabel(String),
    /// Statement prose, sample payload, or a blank separator.
    Body(String),
}

impl StmtLine {
    /// Plain text content of the line (variant drives styling).
    pub(crate) fn text(&self) -> &str {
        match self {
            Self::Meta(text) | Self::Section(text) | Self::SampleLabel(text) | Self::Body(text) => {
                text
            }
        }
    }
}

/// `problem.get` → scrollable statement lines: header fields, the
/// selected language's sections and samples (mirrors `render_problem`).
pub(crate) fn statement_lines(value: &Value) -> Vec<StmtLine> {
    let mut lines = Vec::new();
    let name = value["name"].as_str().unwrap_or("");
    lines.push(StmtLine::Meta(format!(
        "problem     {}{}",
        str_of(&value["problem"]),
        if name.is_empty() {
            String::new()
        } else {
            format!(" ({name})")
        }
    )));
    for (key, field) in [
        ("contest", "contest"),
        ("dir", "dir"),
        ("time_limit", "time_limit"),
        ("memory_limit", "memory_limit"),
        ("url", "url"),
    ] {
        lines.push(StmtLine::Meta(format!(
            "{key:<11} {}",
            str_of(&value[field])
        )));
    }
    lines.push(StmtLine::Meta(format!(
        "score       {}",
        value["score"]
            .as_i64()
            .map_or_else(|| "-".to_string(), |s| format!("{s} points"))
    )));

    let statements = array(&value["statements"]);
    let selected = statements
        .iter()
        .find(|s| {
            s["lang"]
                .as_str()
                .is_some_and(|lang| lang.eq_ignore_ascii_case("ja"))
        })
        .or_else(|| statements.first());
    let Some(statement) = selected else {
        lines.push(StmtLine::Body(String::new()));
        lines.push(StmtLine::Meta(
            "note: no statement languages parsed".to_string(),
        ));
        return lines;
    };
    if let Some(lang) = statement["lang"].as_str() {
        lines.push(StmtLine::Body(String::new()));
        lines.push(StmtLine::Meta(format!("lang        {lang}")));
    }
    for section in array(&statement["sections"]) {
        lines.push(StmtLine::Body(String::new()));
        lines.push(StmtLine::Section(format!(
            "== {} ==",
            str_of(&section["title"])
        )));
        if let Some(body) = section["body_text"].as_str() {
            lines.extend(body.lines().map(|line| StmtLine::Body(line.to_string())));
        }
    }
    for (index, sample) in array(&statement["samples"]).iter().enumerate() {
        let n = index + 1;
        lines.push(StmtLine::Body(String::new()));
        lines.push(StmtLine::SampleLabel(format!("Sample Input {n}")));
        lines.extend(
            sample["input"]
                .as_str()
                .unwrap_or("")
                .lines()
                .map(|line| StmtLine::Body(line.to_string())),
        );
        lines.push(StmtLine::SampleLabel(format!("Sample Output {n}")));
        lines.extend(
            sample["output"]
                .as_str()
                .unwrap_or("")
                .lines()
                .map(|line| StmtLine::Body(line.to_string())),
        );
    }
    lines.push(StmtLine::Body(String::new()));
    lines.push(StmtLine::Meta(format!(
        "note: math, tables, and images may need the browser — {}",
        str_of(&value["url"])
    )));
    lines
}

/// `algorithm.test` → header lines plus the case table and a per-case
/// detail for `selected` (index into `cases`).
pub(crate) fn test_header_lines(report: &Value) -> Vec<String> {
    let mut lines = vec![
        format!(
            "problem      {}{}",
            str_of(&report["problem"]),
            report["task"]
                .as_str()
                .map_or_else(String::new, |t| { format!(" ({t})") })
        ),
        format!(
            "profile      {} ({}, {})",
            str_of(&report["profile"]["id"]),
            str_of(&report["profile"]["origin"]),
            if report["profile"]["workspace_build"].as_bool() == Some(true) {
                "workspace build"
            } else {
                "judge profile"
            }
        ),
        format!(
            "limits       {}ms / {} ({})",
            u64_str(&report["limits"]["time_limit_ms"]),
            report["limits"]["memory_limit_bytes"]
                .as_u64()
                .map_or_else(|| "-".to_string(), crate::cli::format_bytes),
            str_of(&report["limits"]["source"])
        ),
    ];
    let build = &report["build"];
    lines.push(format!(
        "build        {} ({}{}, {}ms)",
        if build["ok"].as_bool() == Some(true) {
            "ok"
        } else {
            "FAILED"
        },
        str_of(&build["mode"]),
        if build["release"].as_bool() == Some(true) {
            ", release"
        } else {
            ", debug"
        },
        u64_str(&build["wall_time_ms"])
    ));
    if build["ok"].as_bool() != Some(true) {
        if let Some(error) = build["error"].as_str() {
            lines.push(format!(
                "build error: {}",
                error.lines().next().unwrap_or("")
            ));
        }
    }
    let summary = &report["summary"];
    if !summary.is_null() {
        lines.push(format!(
            "summary      {} cases: {} pass, {} exec, {} fail, {} error (max {}ms, {} RSS)",
            u64_str(&summary["total"]),
            u64_str(&summary["case_pass"]),
            u64_str(&summary["execution_pass"]),
            u64_str(&summary["case_fail"]),
            u64_str(&summary["error"]),
            u64_str(&summary["max_wall_time_ms"]),
            crate::cli::format_bytes(summary["max_peak_rss_bytes"].as_u64().unwrap_or(0)),
        ));
    }
    for warning in array(&report["warnings"]).iter().filter_map(Value::as_str) {
        lines.push(format!("warning: {warning}"));
    }
    lines
}

fn verdict_label(verdict: &str) -> &'static str {
    match verdict {
        "CasePass" => "PASS",
        "ExecutionPass" => "EXEC",
        "CaseFail" => "FAIL",
        _ => "ERROR",
    }
}

fn failure_label(failure: &Value) -> String {
    failure.as_str().map_or_else(
        || "Error".to_string(),
        |f| {
            f.chars().next().map_or_else(
                || f.to_string(),
                |c| c.to_uppercase().collect::<String>() + &f[1..],
            )
        },
    )
}

/// Case-table rows `[name, kind, result, time/rss]` for `algorithm.test`.
pub(crate) fn test_case_rows(report: &Value) -> Vec<Vec<String>> {
    array(&report["cases"])
        .iter()
        .map(|case| {
            let verdict = case["verdict"].as_str().unwrap_or("Error");
            let mut result = verdict_label(verdict).to_string();
            if verdict == "Error" {
                result = format!("ERROR({})", failure_label(&case["failure"]));
            }
            if case["comparison"]["matched"].as_bool() == Some(false) {
                if let Some(line) = case["comparison"]["first_diff"]["line"].as_u64() {
                    result = format!("FAIL(diff L{line})");
                }
            }
            let metrics = &case["metrics"];
            let time = if metrics.is_null() {
                "-".to_string()
            } else {
                format!(
                    "{}ms {}",
                    u64_str(&metrics["wall_time_ms"]),
                    crate::cli::format_bytes(metrics["peak_rss_bytes"].as_u64().unwrap_or(0))
                )
            };
            vec![str_of(&case["name"]), str_of(&case["kind"]), result, time]
        })
        .collect()
}

/// Detail lines for one selected test case: verdict, metrics, output
/// previews, and the first output diff.
pub(crate) fn test_case_detail(report: &Value, index: usize) -> Vec<String> {
    let Some(case) = array(&report["cases"]).get(index) else {
        return Vec::new();
    };
    let mut lines = vec![format!("case        {}", str_of(&case["name"]))];
    let verdict = case["verdict"].as_str().unwrap_or("Error");
    lines.push(format!(
        "verdict     {}",
        if verdict == "Error" {
            format!("ERROR({})", failure_label(&case["failure"]))
        } else {
            verdict_label(verdict).to_string()
        }
    ));
    let metrics = &case["metrics"];
    if !metrics.is_null() {
        lines.push(format!(
            "metrics     {}ms, {} peak RSS",
            u64_str(&metrics["wall_time_ms"]),
            crate::cli::format_bytes(metrics["peak_rss_bytes"].as_u64().unwrap_or(0))
        ));
    }
    if case["comparison"]["matched"].as_bool() == Some(false) {
        let diff = &case["comparison"]["first_diff"];
        lines.push(format!(
            "diff        first difference at line {}",
            u64_str(&diff["line"])
        ));
        if let Some(expected) = diff["expected"].as_str() {
            lines.push(format!("  expected: {}", expected.trim_end()));
        }
        if let Some(actual) = diff["actual"].as_str() {
            lines.push(format!("  actual:   {}", actual.trim_end()));
        }
    }
    for (label, field) in [("stdout", "stdout_preview"), ("stderr", "stderr_preview")] {
        if let Some(text) = case[field].as_str().filter(|t| !t.is_empty()) {
            lines.push(String::new());
            lines.push(format!("-- {label} --"));
            lines.extend(text.lines().map(str::to_string));
        }
    }
    lines
}

/// `submit.preview` → confirmation lines (mirrors `render_submit_preview`).
pub(crate) fn submit_preview_lines(value: &Value) -> Vec<String> {
    let submission = &value["submission"];
    let source = &submission["source"];
    let language = &submission["language"];
    let mut lines = vec![
        format!("session     {}", str_of(&submission["session_id"])),
        format!("contest     {}", str_of(&submission["contest"])),
        format!("problem     {}", str_of(&submission["problem"])),
        format!("division    {}", str_of(&submission["division"])),
        format!("account     {}", str_of(&submission["account"])),
        format!(
            "language    {} (query {:?}, id {})",
            str_of(&language["name"]),
            str_of(&language["query"]),
            str_of(&language["id"])
        ),
        format!("source      {}", str_of(&source["path"])),
        format!("sha256      {}", str_of(&source["sha256"])),
        format!("bytes       {}", u64_str(&source["byte_length"])),
    ];
    if let Some(template) = value["workspace"]["template"].as_object() {
        lines.push(format!(
            "template    {} v{} ({})",
            str_of(&template["name"]),
            str_of(&template["version"]),
            str_of(&template["sha256"])
        ));
    }
    lines
}

/// `submit.send` outcome + latest `submit.status` → status lines.
pub(crate) fn submission_lines(value: &Value) -> Vec<String> {
    let submission = &value["submission"];
    let mut lines = vec![
        format!("id          {}", str_of(&submission["id"])),
        format!("state       {}", str_of(&submission["state"])),
        format!("verdict     {}", str_of(&submission["verdict"])),
        format!("official id {}", str_of(&submission["official_id"])),
        format!("problem     {}", str_of(&submission["problem"])),
        format!("language    {}", str_of(&submission["language_name"])),
        format!("attempts    {}", u64_str(&submission["attempt_count"])),
        format!("match       {}", str_of(&submission["match_confidence"])),
    ];
    if let Some(reason) = submission["last_error"].as_str() {
        lines.push(format!("last error  {reason}"));
    }
    if let Some(result) = value["reconcile"]["result"].as_str() {
        lines.push(format!("reconcile   {result}"));
    }
    lines
}

/// `submit.send` result alone → outcome lines.
pub(crate) fn submit_outcome_lines(value: &Value) -> Vec<String> {
    let mut lines = vec![
        format!("outcome     {}", str_of(&value["outcome"]["result"])),
        format!("submission  {}", str_of(&value["submission"]["id"])),
        format!("state       {}", str_of(&value["submission"]["state"])),
    ];
    if let Some(reason) = value["outcome"]["reason"].as_str() {
        lines.push(format!("reason      {reason}"));
    }
    lines
}

/// `submit.list` → table rows `[id, state, verdict, problem, lang, bytes]`.
pub(crate) fn submission_rows(list: &Value) -> Vec<Vec<String>> {
    array(&list["submissions"])
        .iter()
        .map(|s| {
            vec![
                str_of(&s["id"]),
                str_of(&s["state"]),
                s["verdict"].as_str().unwrap_or("-").to_string(),
                str_of(&s["problem"]),
                str_of(&s["language_name"]),
                u64_str(&s["byte_length"]),
            ]
        })
        .collect()
}

/// `heuristic.experiments` → table rows
/// `[id, status, problem, toolset, candidates, promoted]`.
pub(crate) fn experiment_rows(list: &Value) -> Vec<Vec<String>> {
    array(&list["experiments"])
        .iter()
        .map(|e| {
            vec![
                str_of(&e["id"]),
                str_of(&e["status"]),
                str_of(&e["problem"]),
                str_of(&e["toolset"]),
                array(&e["candidates"])
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(","),
                str_of(&e["promoted_candidate"]),
            ]
        })
        .collect()
}

/// `heuristic.eval.status` → progress lines.
pub(crate) fn eval_status_lines(status: &Value) -> Vec<String> {
    let mut lines = vec![
        format!("experiment  {}", str_of(&status["experiment"])),
        format!("status      {}", str_of(&status["status"])),
    ];
    if let Some(elapsed) = status["elapsed_ms"].as_i64() {
        lines.push(format!(
            "elapsed     {}.{:03}s",
            elapsed / 1000,
            elapsed % 1000
        ));
    }
    let counts = &status["counts"];
    let count = |key: &str| counts[key].as_u64().unwrap_or(0);
    lines.push(format!(
        "trials      {} completed, {} failed, {} cancelled, {} running, {} pending ({})",
        count("completed"),
        count("failed"),
        count("cancelled"),
        count("running"),
        count("pending"),
        count("total"),
    ));
    if !status["run"].is_null() {
        lines.push(format!(
            "run         {}{}",
            str_of(&status["run"]["phase"]),
            status["run"]["error"]
                .as_str()
                .map_or_else(String::new, |e| format!(" — {e}"))
        ));
    }
    for trial in array(&status["current"]) {
        lines.push(format!(
            "  running   {} candidate={} seed={} job={} ({})",
            str_of(&trial["trial"]),
            str_of(&trial["candidate"]),
            str_of(&trial["seed"]),
            str_of(&trial["job"]),
            str_of(&trial["job_status"])
        ));
    }
    if !status["last_error"].is_null() {
        let error = &status["last_error"];
        lines.push(format!(
            "last error  {} candidate={} seed={} failure={} detail={}",
            str_of(&error["trial"]),
            str_of(&error["candidate"]),
            str_of(&error["seed"]),
            str_of(&error["failure"]),
            str_of(&error["detail"])
        ));
    }
    lines
}

/// `heuristic.compare` → condition notes plus the candidate stats table.
pub(crate) fn compare_lines(compare: &Value) -> (Vec<String>, Vec<Vec<String>>) {
    let mut lines = vec![
        format!("experiment  {}", str_of(&compare["experiment"])),
        format!(
            "baseline    {} / {}",
            str_of(&compare["baseline"]["experiment"]),
            str_of(&compare["baseline"]["candidate"])
        ),
    ];
    let differences = array(&compare["conditions"]["differences"]);
    if differences.is_empty() {
        lines.push("conditions   identical".to_string());
    } else {
        lines.push(format!("conditions   {} difference(s):", differences.len()));
        for diff in differences {
            lines.push(format!(
                "  {}: subject={} baseline={}",
                str_of(&diff["field"]),
                str_of(&diff["subject"]),
                str_of(&diff["baseline"])
            ));
        }
    }
    lines.push("note: scores are local evaluation results, not official ranks".to_string());

    let rows = array(&compare["candidates"])
        .iter()
        .map(|c| {
            let stats = &c["aggregate"]["stats"];
            let stat = |key: &str| f64_str(&stats[key], 2);
            let versus = &c["versus_baseline"];
            let pairing = if versus.is_null() {
                "-".to_string()
            } else {
                format!(
                    "{}/{}/{} (n={})",
                    versus["improved"], versus["regressed"], versus["tied"], versus["paired"]
                )
            };
            vec![
                str_of(&c["candidate"]),
                c["aggregate"]["valid"].to_string(),
                stat("sum"),
                stat("mean"),
                stat("median"),
                format!("{}..{}", stat("q1"), stat("q3")),
                stat("variance"),
                pairing,
                array(&versus["outliers"]).len().to_string(),
            ]
        })
        .collect();
    (lines, rows)
}

/// `auth.status` → status lines (mirrors `render_auth_report`).
pub(crate) fn auth_lines(value: &Value) -> Vec<String> {
    let mut lines = vec![
        format!("state       {}", str_of(&value["state"])),
        format!("stored      {}", value["stored"]),
        format!("account     {}", str_of(&value["account"])),
        format!("expiry      {}", i64_str(&value["expiry"])),
    ];
    let live = &value["live"];
    if live["ok"].as_bool() == Some(true) {
        lines.push(format!(
            "live        {} (GET /settings)",
            str_of(&live["state"])
        ));
    } else {
        lines.push(format!(
            "live        check failed: {}",
            str_of(&live["error"])
        ));
        lines.push(format!("reauth      {}", str_of(&value["reauth"])));
    }
    if value["state"].as_str() == Some("anonymous") || value["stored"].as_bool() == Some(false) {
        lines.push(String::new());
        lines.push(
            "hint: press i to paste the REVEL_SESSION cookie (or `ac auth import`)".to_string(),
        );
    }
    lines
}

/// `ping` → daemon identity lines.
pub(crate) fn ping_lines(value: &Value) -> Vec<String> {
    vec![
        format!("version     {}", str_of(&value["version"])),
        format!("pid         {}", u64_str(&value["pid"])),
    ]
}

// ---------------------------------------------------------------------------
// Analysis screens (#158): spec view, bound result, io skeleton.
// ---------------------------------------------------------------------------

/// One styled line of the analysis screens. The variant tells `ui.rs`
/// which style to apply; [`SpecLine::text`] (test-only) yields the
/// plain content.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SpecLine {
    /// `key         value` metadata row.
    Meta(String),
    /// `== title ==` section heading.
    Section(String),
    /// Lines that must not be missed: uninterpreted spec items,
    /// non-sound bound derivations, open assumptions.
    Warn(String),
    /// Regular content line.
    Body(String),
    /// Generated source code (io skeleton preview).
    Code(String),
}

impl SpecLine {
    /// Plain text content of the line (variant drives styling).
    pub(crate) fn text(&self) -> &str {
        match self {
            Self::Meta(text)
            | Self::Section(text)
            | Self::Warn(text)
            | Self::Body(text)
            | Self::Code(text) => text,
        }
    }
}

fn spec_meta(key: &str, value: impl std::fmt::Display) -> SpecLine {
    SpecLine::Meta(format!("{key:<11} {value}"))
}

/// Renders one `ac-spec` symbol type projection (`"int"`, `"unknown"`,
/// or the string object) as a short label.
fn symbol_type_text(ty: &Value) -> String {
    match ty {
        Value::String(name) => name.clone(),
        Value::Object(map) if map.get("kind").and_then(Value::as_str) == Some("string") => {
            let len = map.get("len").filter(|v| !v.is_null()).map_or_else(
                || "?".to_string(),
                |v| v.as_str().unwrap_or("?").to_string(),
            );
            format!("string(len={len})")
        }
        _ => "?".to_string(),
    }
}

/// Flattens one [`Schema`](ac_spec::Schema) projection node into
/// indented display lines. `unknown` nodes are warnings — the spec
/// deliberately preserves what it could not interpret.
fn schema_lines(schema: &Value, depth: usize) -> Vec<SpecLine> {
    let indent = "  ".repeat(depth);
    let kind = schema["kind"].as_str().unwrap_or("?");
    let line = |text: String, warn: bool| {
        if warn {
            SpecLine::Warn(format!("{indent}{text}"))
        } else {
            SpecLine::Body(format!("{indent}{text}"))
        }
    };
    match kind {
        "scalar" => vec![line(
            format!(
                "scalar {} ({})",
                str_of(&schema["symbol"]),
                str_of(&schema["encoding"])
            ),
            false,
        )],
        "record" => {
            let mut out = vec![line("record".to_string(), false)];
            for field in array(&schema["fields"]) {
                out.extend(schema_lines(field, depth + 1));
            }
            out
        }
        "repeat" => {
            let mut out = vec![line(
                format!(
                    "repeat count={} index={}",
                    schema["count"].as_str().unwrap_or("?"),
                    str_of(&schema["index"])
                ),
                false,
            )];
            out.extend(schema_lines(&schema["body"], depth + 1));
            out
        }
        "choice" => {
            let mut out = vec![line("choice".to_string(), false)];
            for arm in array(&schema["arms"]) {
                out.push(line(format!("when {}", str_of(&arm["value"])), false));
                out.extend(schema_lines(&arm["body"], depth + 1));
            }
            out
        }
        "sequence" => {
            let mut out = vec![line("sequence".to_string(), false)];
            for item in array(&schema["items"]) {
                out.extend(schema_lines(item, depth + 1));
            }
            out
        }
        "line" => {
            let mut out = vec![line("line".to_string(), false)];
            out.extend(schema_lines(&schema["body"], depth + 1));
            out
        }
        "until_eof" => {
            let mut out = vec![line("until_eof".to_string(), false)];
            out.extend(schema_lines(&schema["body"], depth + 1));
            out
        }
        "repeat_until" => {
            let mut out = vec![line(
                format!(
                    "repeat_until stop={}",
                    schema["stop_condition"]
                        .as_str()
                        .map_or_else(|| "?".to_string(), str::to_string)
                ),
                false,
            )];
            out.extend(schema_lines(&schema["test_read"], depth + 1));
            out.extend(schema_lines(&schema["body"], depth + 1));
            out
        }
        "unknown" => vec![line(format!("unknown: {}", str_of(&schema["note"])), true)],
        _ => vec![line(format!("{kind} (?)"), false)],
    }
}

/// Maps a constraint `op` wire name to its math symbol.
fn rel_op_symbol(op: &str) -> &str {
    match op {
        "lt" => "<",
        "le" => "<=",
        "gt" => ">",
        "ge" => ">=",
        "eq" => "==",
        "ne" => "!=",
        other => other,
    }
}

/// One-line summary of a projected constraint node. Nested structure is
/// summarized by arity; the full JSON stays available in `spec.json`.
fn constraint_summary(constraint: &Value) -> SpecLine {
    let kind = constraint["kind"].as_str().unwrap_or("?");
    let text = match kind {
        "compare" => format!(
            "{} {} {}",
            str_of(&constraint["lhs"]),
            rel_op_symbol(constraint["op"].as_str().unwrap_or("?")),
            str_of(&constraint["rhs"])
        ),
        "and" | "or" => format!("{kind} ({} items)", array(&constraint["items"]).len()),
        "implies" => "implies".to_string(),
        "forall" => {
            let binders = array(&constraint["binders"])
                .iter()
                .map(|b| {
                    format!(
                        "{} ∈ {}..{}",
                        str_of(&b["var"]),
                        str_of(&b["lo"]),
                        str_of(&b["hi"])
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("forall {binders}")
        }
        "domain" => format!(
            "domain {} ∈ {{{}}}",
            str_of(&constraint["symbol"]),
            array(&constraint["values"])
                .iter()
                .map(|v| v.as_str().unwrap_or("?").to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        "global_predicate" => {
            let predicate = &constraint["predicate"];
            let mut name = predicate["kind"].as_str().unwrap_or("?").to_string();
            for (key, value) in predicate.as_object().into_iter().flatten() {
                if key != "kind" {
                    let _ = write!(name, " {key}={}", str_of(value));
                }
            }
            format!(
                "{} on {} args={}",
                name,
                str_of(&constraint["target"]),
                array(&constraint["args"]).len()
            )
        }
        "unknown" => format!("unknown: {}", str_of(&constraint["note"])),
        _ => kind.to_string(),
    };
    // Uninterpreted constraints get the warning style, same as
    // `unparsed` statement lines — they are never hidden.
    if kind == "unknown" {
        SpecLine::Warn(format!("  {text}"))
    } else {
        SpecLine::Body(format!("  {text}"))
    }
}

/// `spec.get` report → display lines: provenance header, symbols,
/// input schema, constraints, output/limits evidence, and every
/// `unparsed` item (the conservative-fallback contract requires the
/// leftovers to stay visible).
pub(crate) fn spec_lines(report: &Value) -> Vec<SpecLine> {
    let spec = &report["spec"];
    let mut lines = vec![
        spec_meta("problem", str_of(&report["problem"])),
        spec_meta("task", str_of(&report["task"])),
        spec_meta("lang", str_of(&spec["language"])),
        spec_meta(
            "complete",
            if spec["unparsed"].as_array().is_some_and(Vec::is_empty) {
                "yes".to_string()
            } else {
                format!("NO ({} unparsed)", array(&spec["unparsed"]).len())
            },
        ),
        spec_meta("spec", str_of(&report["spec_path"])),
    ];
    if report["meta"].is_object() {
        let meta = &report["meta"];
        lines.push(SpecLine::Body(String::new()));
        lines.push(SpecLine::Section("== provenance ==".to_string()));
        lines.push(spec_meta("source", str_of(&meta["source"])));
        lines.push(spec_meta("fetched", i64_str(&meta["fetched_at"])));
        lines.push(spec_meta("hash", str_of(&meta["content_hash"])));
    }

    let symbols = array(&spec["symbols"]);
    if !symbols.is_empty() {
        lines.push(SpecLine::Body(String::new()));
        lines.push(SpecLine::Section("== symbols ==".to_string()));
        for symbol in symbols {
            lines.push(SpecLine::Body(format!(
                "  {} ({}) {}",
                str_of(&symbol["id"]),
                str_of(&symbol["display"]),
                symbol_type_text(&symbol["ty"])
            )));
        }
    }

    lines.push(SpecLine::Body(String::new()));
    lines.push(SpecLine::Section("== input schema ==".to_string()));
    lines.extend(schema_lines(&spec["input"], 1));

    let constraints = array(&spec["constraints"]);
    lines.push(SpecLine::Body(String::new()));
    lines.push(SpecLine::Section(format!(
        "== constraints ({}) ==",
        constraints.len()
    )));
    for (index, constraint) in constraints.iter().enumerate() {
        let mut entry = constraint_summary(constraint);
        if let SpecLine::Body(text) | SpecLine::Warn(text) = &mut entry {
            *text = format!("{}. {}", index + 1, &text[2..]);
        }
        lines.push(entry);
    }
    if constraints.is_empty() {
        lines.push(SpecLine::Body("  (none)".to_string()));
    }

    lines.extend(spec_evidence_lines(spec));
    lines
}

/// Limits/output evidence plus every `unparsed` leftover. Unparsed items
/// are the point of the conservative fallback — always rendered, never
/// folded away.
fn spec_evidence_lines(spec: &Value) -> Vec<SpecLine> {
    let mut lines = Vec::new();
    let limits = &spec["limits"];
    lines.push(SpecLine::Body(String::new()));
    lines.push(SpecLine::Section("== limits ==".to_string()));
    lines.push(spec_meta(
        "time",
        limits["time_ms"]
            .as_u64()
            .map_or_else(|| "-".to_string(), |ms| format!("{ms} ms")),
    ));
    lines.push(spec_meta(
        "memory",
        limits["memory_bytes"]
            .as_u64()
            .map_or_else(|| "-".to_string(), crate::cli::format_bytes),
    ));
    let output_lines = array(&spec["output"]["lines"]);
    if !output_lines.is_empty() || !spec["output"]["repeat_count"].is_null() {
        lines.push(SpecLine::Body(String::new()));
        lines.push(SpecLine::Section("== output ==".to_string()));
        lines.push(spec_meta("lines", output_lines.len()));
        if let Some(repeat) = spec["output"]["repeat_count"].as_str() {
            lines.push(spec_meta("repeat", repeat));
        }
    }

    let unparsed = array(&spec["unparsed"]);
    lines.push(SpecLine::Body(String::new()));
    lines.push(SpecLine::Section(format!(
        "== unparsed ({}) ==",
        unparsed.len()
    )));
    if unparsed.is_empty() {
        lines.push(SpecLine::Body("  none".to_string()));
    }
    for item in unparsed {
        let mut text = format!(
            "  [{}] {}: {}",
            str_of(&item["stage"]),
            str_of(&item["section"]),
            str_of(&item["text"])
        );
        if let Some(reason) = item["reason"].as_str() {
            let _ = write!(text, " — {reason}");
        }
        lines.push(SpecLine::Warn(text));
    }

    for note in array(&spec["notes"]).iter().filter_map(Value::as_str) {
        lines.push(SpecLine::Body(String::new()));
        lines.push(SpecLine::Warn(format!("note: {note}")));
    }
    lines
}

/// Maps one shared [`BoundLine`] onto its styled [`SpecLine`]
/// counterpart. All `BoundResult` formatting lives in
/// `crate::bound_display` so the TUI and the CLI `ac analyze source`
/// report render the same meaning (#242).
fn spec_bound_line(line: BoundLine) -> SpecLine {
    match line {
        BoundLine::Meta(text) => SpecLine::Meta(text),
        BoundLine::Section(text) => SpecLine::Section(text),
        BoundLine::Warn(text) => SpecLine::Warn(text),
        BoundLine::Body(text) => SpecLine::Body(text),
    }
}

fn spec_bound_lines(lines: Vec<BoundLine>) -> Vec<SpecLine> {
    lines.into_iter().map(spec_bound_line).collect()
}

/// `max.solve` report → display lines. The guarantee axes are printed
/// individually (ADR-0010 D-1) and non-sound derivations
/// (`estimate`/`empirical`/`unknown`) are styled as warnings so an
/// empirical margin can never read as a sound bound (D-2).
pub(crate) fn bound_lines(report: &Value) -> Vec<SpecLine> {
    let result = &report["result"];
    let mut lines = vec![
        spec_meta("result", str_of(&report["name"])),
        spec_meta("cost", str_of(&report["cost"])),
        spec_meta("method", str_of(&report["method"])),
        spec_meta("exact", report["exact"].as_bool().unwrap_or(false)),
        spec_meta("saved", str_of(&report["path"])),
        SpecLine::Body(String::new()),
        SpecLine::Section("== guarantee axes ==".to_string()),
    ];
    lines.extend(bound_axes_lines(result));
    lines.extend(bound_value_lines(result, Some(report)));
    lines.extend(bound_tail_lines(result, Some(report)));
    lines
}

/// The seven guarantee axes of one `BoundResult` JSON.
fn bound_axes_lines(result: &Value) -> Vec<SpecLine> {
    spec_bound_lines(bound_display::axes_lines(result))
}

/// `== value ==` section of one `BoundResult`: symbolic expression,
/// numeric endpoints, and the objective witness. `wrapper` is the
/// `max.solve` report when the result came from `max.solve` (its
/// top-level `witness` is the fallback); `None` for raw
/// `source.analyze` bound entries, which carry no wrapper.
fn bound_value_lines(result: &Value, wrapper: Option<&Value>) -> Vec<SpecLine> {
    spec_bound_lines(bound_display::value_lines(result, wrapper))
}

/// One styled assumption row shared by `BoundResult` tails and the
/// `source.analyze` I/O assumptions. Open (non-discharged) states are
/// warnings — they qualify every dependent conclusion.
fn assumption_line(assumption: &Value) -> SpecLine {
    spec_bound_line(bound_display::assumption_line(assumption))
}

/// Assumptions, evidence, unresolved items, and solver detail of a
/// `BoundResult`. Open assumptions and unresolved items are
/// warnings — they qualify the guarantee, never hidden. `wrapper` is
/// the `max.solve` report when present; it alone carries the
/// solver-level `detail` note.
fn bound_tail_lines(result: &Value, wrapper: Option<&Value>) -> Vec<SpecLine> {
    spec_bound_lines(bound_display::tail_lines(result, wrapper))
}

/// `io.generate` report → header lines plus the skeleton source as
/// [`SpecLine::Code`] rows (scrollable preview; `w` persists it).
pub(crate) fn io_lines(report: &Value) -> Vec<SpecLine> {
    let mut lines = vec![
        spec_meta("problem", str_of(&report["problem"])),
        spec_meta("task", str_of(&report["task"])),
        spec_meta("style", str_of(&report["style"])),
        spec_meta("std_only", report["std_only"].as_bool().unwrap_or(false)),
    ];
    if let Some(path) = report["path"].as_str() {
        lines.push(spec_meta("saved", path));
    } else {
        lines.push(spec_meta("saved", "(preview only — w writes)"));
    }
    lines.push(SpecLine::Body(String::new()));
    if let Some(source) = report["source"].as_str() {
        lines.extend(source.lines().map(|line| SpecLine::Code(line.to_string())));
    }
    lines
}

// ---------------------------------------------------------------------------
// Source-analysis screen (#201, RA2-4): `source.analyze` run lifecycle and
// the `SourceAnalyzeReport` document. The TUI renders IPC payloads only —
// every fact below is daemon-produced; nothing is recomputed here.
// ---------------------------------------------------------------------------

/// Whether a `source.analyze.status` phase string is terminal —
/// polling stops once the daemon reports `finished`, `failed`,
/// `cancelled`, or `timed_out` (#218).
pub(crate) fn source_terminal(status: &str) -> bool {
    matches!(status, "finished" | "failed" | "cancelled" | "timed_out")
}

/// Idle-screen instructions shown before the first `source.analyze`
/// submit. The run is expensive (a Charon compile), so it never starts
/// implicitly.
pub(crate) fn source_idle_lines(problem: &str) -> Vec<SpecLine> {
    vec![
        spec_meta("problem", problem),
        SpecLine::Body(String::new()),
        SpecLine::Body(
            "Static source analysis: snapshot → Charon → Program IR → binding + bounds."
                .to_string(),
        ),
        SpecLine::Body(
            "Requires the persisted spec (`b` builds it on the analysis screen) and Charon."
                .to_string(),
        ),
        SpecLine::Body("press s to start · x cancels while running · r reruns".to_string()),
    ]
}

/// Latest `source.analyze.status` document → progress/terminal header
/// lines. The embedded `report` is rendered separately by
/// [`source_report_lines`] once the phase is `finished`.
pub(crate) fn source_status_lines(status: &Value) -> Vec<SpecLine> {
    let mut lines = vec![
        spec_meta("run", str_of(&status["run"])),
        spec_meta("status", str_of(&status["status"])),
        spec_meta("problem", str_of(&status["problem"])),
        spec_meta("task", str_of(&status["task"])),
    ];
    if let Some(elapsed) = status["elapsed_ms"].as_i64() {
        lines.push(spec_meta(
            "elapsed",
            format!("{}.{:03}s", elapsed / 1000, elapsed % 1000),
        ));
    }
    if let Some(error) = status["report_error"].as_str().filter(|e| !e.is_empty()) {
        lines.push(SpecLine::Warn(format!("report fetch failed: {error}")));
    }
    let error = status["error"].as_str().unwrap_or("");
    if !error.is_empty() {
        lines.push(SpecLine::Warn(format!("error: {error}")));
        if error.contains("Charon") {
            lines.push(SpecLine::Warn(
                "hint: install Charon to enable static source analysis".to_string(),
            ));
        }
    }
    match status["status"].as_str() {
        Some("finished")
            if status["report"].is_null() && status["report_bytes"].as_u64().unwrap_or(0) == 0 =>
        {
            lines.push(SpecLine::Warn(
                "finished without a report payload".to_string(),
            ));
        }
        Some("cancelled") => {
            lines.push(SpecLine::Body(
                "run cancelled — press r to start a new analysis".to_string(),
            ));
        }
        Some("timed_out") => {
            lines.push(SpecLine::Body(
                "run exceeded its job time budget — press r to retry with a larger \
                 budget (`--job-timeout-secs` / `AC_ANALYZE_JOB_TIMEOUT_SECS`)"
                    .to_string(),
            ));
        }
        Some("failed") => {
            lines.push(SpecLine::Body("press r to retry".to_string()));
        }
        _ => {}
    }
    lines
}

/// Extraction provenance block of a `SourceAnalyzeReport`: snapshot
/// facts, Charon/toolchain versions, cache hit, and lowering stats.
fn source_extraction_lines(extraction: &Value) -> Vec<SpecLine> {
    let mut lines = vec![
        SpecLine::Body(String::new()),
        SpecLine::Section("== extraction ==".to_string()),
        spec_meta("kind", str_of(&extraction["kind"])),
    ];
    if let Some(entry) = extraction["entry"].as_str() {
        lines.push(spec_meta("entry", entry));
    }
    lines.push(spec_meta("files", u64_str(&extraction["files"])));
    let digest = str_of(&extraction["snapshot_digest"]);
    lines.push(spec_meta(
        "snapshot",
        if digest.len() > 12 {
            format!("{}…", &digest[..12])
        } else {
            digest
        },
    ));
    lines.push(spec_meta("charon", str_of(&extraction["charon_version"])));
    lines.push(spec_meta(
        "toolchain",
        str_of(&extraction["toolchain_version"]),
    ));
    lines.push(spec_meta(
        "cache",
        if extraction["from_cache"].as_bool() == Some(true) {
            "hit".to_string()
        } else {
            "miss".to_string()
        },
    ));
    lines.push(spec_meta(
        "elapsed",
        format!("{} ms", u64_str(&extraction["elapsed_ms"])),
    ));
    lines.push(spec_meta(
        "functions",
        format!(
            "{} lowered, {} opaque-body",
            u64_str(&extraction["functions_lowered"]),
            u64_str(&extraction["functions_opaque_body"])
        ),
    ));
    lines.push(spec_meta(
        "opaque_ir",
        u64_str(&extraction["opaque_instructions"]),
    ));
    for diagnostic in array(&extraction["lowering_diagnostics"])
        .iter()
        .filter_map(Value::as_str)
    {
        lines.push(SpecLine::Warn(format!("  lowering: {diagnostic}")));
    }
    lines
}

/// `ac-binding` report block: status, counts, every mismatch and trip
/// check. Mismatches and unverified trips are warnings — they are the
/// evidence that the program may not match the spec.
fn source_binding_lines(binding: &Value) -> Vec<SpecLine> {
    let mut lines = vec![
        SpecLine::Body(String::new()),
        SpecLine::Section("== binding ==".to_string()),
    ];
    if binding.is_null() {
        lines.push(SpecLine::Body("  none (no entry trace)".to_string()));
        return lines;
    }
    let status = str_of(&binding["status"]);
    if status == "matched" {
        lines.push(spec_meta("status", status));
    } else {
        lines.push(SpecLine::Warn(format!("{:<11} {}", "status", status)));
    }
    lines.push(spec_meta(
        "events",
        format!(
            "{} bindings, {} mismatches, {} trip checks, {} opaque reads, {} writes, {} bulk reads",
            array(&binding["bindings"]).len(),
            array(&binding["mismatches"]).len(),
            array(&binding["trip_checks"]).len(),
            u64_str(&binding["opaque_reads"]),
            u64_str(&binding["writes"]),
            u64_str(&binding["bulk_reads"]),
        ),
    ));
    for mismatch in array(&binding["mismatches"]) {
        let mut text = format!(
            "  [{}] {}",
            str_of(&mismatch["kind"]),
            str_of(&mismatch["detail"])
        );
        if mismatch["ir_span"].is_object() {
            let _ = write!(
                text,
                " — {}",
                bound_display::span_text(&mismatch["ir_span"])
            );
        }
        lines.push(SpecLine::Warn(text));
    }
    for check in array(&binding["trip_checks"]) {
        let relation = str_of(&check["relation"]);
        let text = format!(
            "  trip #{}: {} — {}",
            u64_str(&check["instance"]),
            relation,
            str_of(&check["detail"])
        );
        lines.push(if relation == "exact" {
            SpecLine::Body(text)
        } else {
            SpecLine::Warn(text)
        });
    }
    for note in array(&binding["notes"]).iter().filter_map(Value::as_str) {
        lines.push(SpecLine::Warn(format!("  note: {note}")));
    }
    lines
}

/// `name=count, …` rendering of a `FunctionSummary` contract map.
fn contract_counts(map: &Value) -> String {
    map.as_object().map_or_else(
        || "-".to_string(),
        |entries| {
            entries
                .iter()
                .map(|(name, count)| format!("{name}={}", u64_str(count)))
                .collect::<Vec<_>>()
                .join(", ")
        },
    )
}

/// Per-function I/O contract summaries plus the global I/O
/// assumptions issued during interpretation.
fn source_io_lines(report: &Value) -> Vec<SpecLine> {
    let summaries = array(&report["io_summaries"]);
    let assumptions = array(&report["io_assumptions"]);
    if summaries.is_empty() && assumptions.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![
        SpecLine::Body(String::new()),
        SpecLine::Section(format!("== io contracts ({}) ==", summaries.len())),
    ];
    for summary in summaries {
        let exhausted = summary["budget_exhausted"].as_bool() == Some(true);
        let mut text = format!(
            "  {}: in=[{}] out=[{}] opaque={} tok={} line={} byte={}",
            str_of(&summary["function"]),
            contract_counts(&summary["input_contracts"]),
            contract_counts(&summary["output_contracts"]),
            u64_str(&summary["opaque_io"]),
            u64_str(&summary["token_consumes"]),
            u64_str(&summary["line_consumes"]),
            u64_str(&summary["byte_consumes"]),
        );
        if exhausted {
            text.push_str(" (budget exhausted)");
        }
        lines.push(if exhausted {
            SpecLine::Warn(text)
        } else {
            SpecLine::Body(text)
        });
    }
    if !assumptions.is_empty() {
        lines.push(SpecLine::Body(String::new()));
        lines.push(SpecLine::Section(format!(
            "== io assumptions ({}) ==",
            assumptions.len()
        )));
        for assumption in assumptions {
            lines.push(assumption_line(assumption));
        }
    }
    lines
}

// ---------------------------------------------------------------------------
// Source-analysis bounds browser (#242, ADR-0012 D-3): the finished
// report's `bounds` array is navigated summary → detail instead of
// dumped sequentially. Summaries carry the time/space class, the
// finite/`Unknown`/conditional honesty flags, and the expression's
// spec-correlation status; the detail pane reuses the shared
// `bound_display` rendering (axes → expression/variables → endpoints
// → witness → assumptions → evidence spans → unresolved).
// ---------------------------------------------------------------------------

/// One bound of a finished `source.analyze` report, paired with its
/// [`bound_display::BoundSummary`] and original `bounds` index.
pub(crate) struct BoundEntry<'a> {
    /// 0-based position inside `report.bounds`.
    pub index: usize,
    /// The `BoundResult` JSON.
    pub bound: &'a Value,
    /// Precomputed summary (scope, cost class, endpoints, flags).
    pub summary: bound_display::BoundSummary,
}

/// `report.bounds` filtered by `filter` and ordered by `sort`, each
/// paired with its summary. `index` stays the original position so the
/// detail header matches the daemon's emission order.
pub(crate) fn source_bound_entries(
    report: &Value,
    filter: bound_display::BoundClassFilter,
    sort: bound_display::BoundSort,
) -> Vec<BoundEntry<'_>> {
    let mut entries: Vec<BoundEntry> = array(&report["bounds"])
        .iter()
        .enumerate()
        .map(|(index, bound)| BoundEntry {
            index,
            bound,
            summary: bound_display::bound_summary(bound),
        })
        .filter(|entry| filter.matches(entry.summary.class))
        .collect();
    if sort == bound_display::BoundSort::CostKind {
        entries.sort_by(|a, b| {
            (
                a.summary.class.rank(),
                &a.summary.cost_kind,
                &a.summary.scope,
            )
                .cmp(&(
                    b.summary.class.rank(),
                    &b.summary.cost_kind,
                    &b.summary.scope,
                ))
        });
    }
    entries
}

/// Summary-table rows `[#, scope, cost (class), derivation, endpoints,
/// flags]` for the bounds browser.
pub(crate) fn source_bound_rows(entries: &[BoundEntry<'_>]) -> Vec<Vec<String>> {
    entries
        .iter()
        .enumerate()
        .map(|(row, entry)| bound_display::summary_cells(&entry.summary, row))
        .collect()
}

/// Detail lines of the selected bound: the shared
/// [`bound_display::detail_lines`] body (scope/cost header → axes →
/// expression + variables → endpoints → witness → assumptions →
/// evidence spans → unresolved) styled for the TUI.
pub(crate) fn source_bound_detail_lines(entry: &BoundEntry<'_>) -> Vec<SpecLine> {
    spec_bound_lines(bound_display::detail_lines(entry.bound, entry.index))
}

/// `SourceAnalyzeReport` → the run-context lines: provenance header,
/// extraction, binding, I/O contracts, and the program errors/notes
/// tail — everything except the per-bound detail, which the bounds
/// browser renders separately. Used for the context pane of the
/// finished report and for reports without bounds.
pub(crate) fn source_context_lines(report: &Value) -> Vec<SpecLine> {
    let mut lines = vec![
        spec_meta("problem", str_of(&report["problem"])),
        spec_meta("task", str_of(&report["task"])),
        spec_meta("spec", str_of(&report["spec_path"])),
    ];
    lines.extend(source_extraction_lines(&report["extraction"]));
    lines.extend(source_binding_lines(&report["binding"]));
    lines.extend(source_io_lines(report));

    let errors = array(&report["program_errors"]);
    if !errors.is_empty() {
        lines.push(SpecLine::Body(String::new()));
        lines.push(SpecLine::Section(format!(
            "== program errors ({}) ==",
            errors.len()
        )));
        for error in errors {
            lines.push(SpecLine::Warn(format!("  {}", str_of(error))));
        }
    }
    let notes = array(&report["notes"]);
    if !notes.is_empty() {
        lines.push(SpecLine::Body(String::new()));
        lines.push(SpecLine::Section("== notes ==".to_string()));
        for note in notes {
            lines.push(SpecLine::Warn(format!("note: {}", str_of(note))));
        }
    }
    lines
}

// ---------------------------------------------------------------------------
// AHC (heuristic) flow views (#240)
// ---------------------------------------------------------------------------

/// Heuristic Home launcher action labels, in row order (matches
/// [`super::heuristic_home_action`]).
pub(crate) fn heuristic_home_action_rows() -> Vec<String> {
    vec![
        "resume a heuristic session…".to_string(),
        "find an AHC contest…".to_string(),
        "heuristic experiments…".to_string(),
        "status & sign-in…".to_string(),
    ]
}

/// `session.list` filtered to `kind == "heuristic"` → the same table
/// rows as [`session_rows`].
pub(crate) fn heuristic_session_rows(list: &Value) -> Vec<Vec<String>> {
    array(&list["sessions"])
        .iter()
        .filter(|s| s["kind"].as_str() == Some("heuristic"))
        .map(|s| {
            vec![
                str_of(&s["id"]),
                str_of(&s["phase"]),
                s["contest"]["slug"]
                    .as_str()
                    .map_or_else(|| "-".to_string(), str::to_string),
                s["workspace_root"].as_str().unwrap_or("-").to_string(),
            ]
        })
        .collect()
}

/// `heuristic.toolsets.list` → table rows
/// `[id, contest, problem, status, protocol, score]` (mirrors
/// `render_toolsets`).
pub(crate) fn toolset_rows(list: &Value) -> Vec<Vec<String>> {
    array(&list["toolsets"])
        .iter()
        .map(|t| {
            vec![
                str_of(&t["id"]),
                str_of(&t["contest"]),
                str_of(&t["problem"]),
                str_of(&t["status"]),
                str_of(&t["protocol"]),
                str_of(&t["score_direction"]),
            ]
        })
        .collect()
}

/// `heuristic.seeds.list` → table rows `[sel, id, kind, seeds]`; `sel`
/// marks rows toggled into the next experiment define.
pub(crate) fn seed_set_rows(list: &Value, selected: &[String]) -> Vec<Vec<String>> {
    array(&list["seed_sets"])
        .iter()
        .map(|s| {
            let id = str_of(&s["id"]);
            vec![
                if selected.contains(&id) {
                    "*".to_string()
                } else {
                    " ".to_string()
                },
                id,
                str_of(&s["kind"]),
                array(&s["entries"]).len().to_string(),
            ]
        })
        .collect()
}

/// `session.get` → hub header lines (contest binding, phase, workspace).
pub(crate) fn hub_session_lines(detail: &Value) -> Vec<String> {
    vec![
        format!("session     {}", str_of(&detail["id"])),
        format!("kind        {}", str_of(&detail["kind"])),
        format!("phase       {}", str_of(&detail["phase"])),
        format!(
            "contest     {}",
            detail["contest"]["slug"]
                .as_str()
                .map_or_else(|| "-".to_string(), str::to_string)
        ),
        format!(
            "workspace   {}",
            detail["workspace_root"].as_str().unwrap_or("-")
        ),
    ]
}

/// `heuristic.toolsets.prepare` → result lines (mirrors
/// `render_toolset_prepare`).
pub(crate) fn toolset_prepare_lines(value: &Value) -> Vec<String> {
    let toolset = &value["toolset"];
    let mut lines = vec![
        format!("toolset     {}", str_of(&toolset["id"])),
        format!("status      {}", str_of(&value["status"])),
        format!("problem     {}", str_of(&toolset["problem"])),
        format!("protocol    {}", str_of(&toolset["protocol"])),
        format!("source      {}", str_of(&toolset["source_url"])),
        format!(
            "install     {}",
            value["install_root"].as_str().unwrap_or("-")
        ),
    ];
    if let Some(archive) = toolset["archive_sha256"].as_str() {
        lines.push(format!(
            "archive     {}…",
            &archive[..archive.len().min(16)]
        ));
    }
    if let Some(seeds) = toolset["seeds_version"].as_str() {
        lines.push(format!("seeds       {seeds}"));
    }
    let probe = array(&value["probe"]);
    if !probe.is_empty() {
        lines.push(format!(
            "probe       {}",
            probe
                .iter()
                .map(|p| {
                    format!(
                        "{}:{}",
                        str_of(&p["tool"]),
                        if p["ok"].as_bool() == Some(true) {
                            "ok"
                        } else {
                            "fail"
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    lines
}

/// `heuristic.seeds.define` → result lines (mirrors `render_seed_set`).
pub(crate) fn seed_define_lines(value: &Value) -> Vec<String> {
    vec![
        format!("seed set    {}", str_of(&value["id"])),
        format!("toolset     {}", str_of(&value["toolset"])),
        format!("kind        {}", str_of(&value["kind"])),
        format!("seeds       {}", array(&value["entries"]).len()),
    ]
}

/// `heuristic.experiments.define` → result lines (mirrors
/// `render_experiment_define`).
pub(crate) fn experiment_define_lines(value: &Value) -> Vec<String> {
    let record = &value["experiment"];
    let mut lines = vec![
        format!("experiment  {}", str_of(&record["id"])),
        format!("status      {}", str_of(&record["status"])),
        format!("problem     {}", str_of(&record["problem"])),
        format!("toolset     {}", str_of(&record["toolset"])),
        format!("candidates  {}", array(&record["candidates"]).len()),
    ];
    if let Some(format) = value["manifest"]["format"].as_u64() {
        lines.push(format!("manifest    v{format}"));
    }
    lines
}

/// Heuristic submit preview lines: resolved target, language, the
/// promoted (or requested) candidate with its source pin, and every
/// manifest candidate's pinned sha. `notes` carries degraded fetch
/// warnings (selection/manifest unavailable) — the daemon
/// re-validates at send time.
pub(crate) fn heuristic_submit_lines(
    experiment: &str,
    target: &super::ResolvedTarget,
    selection: Option<&Value>,
    manifest: Option<&Value>,
    notes: &[String],
    language: &str,
) -> Vec<String> {
    let mut lines = vec![
        format!("experiment  {experiment}"),
        format!("contest     {}", target.contest.as_deref().unwrap_or("-")),
        format!("language    {language}"),
    ];
    let promoted = selection.and_then(|s| s["candidate"].as_str());
    match promoted {
        Some(candidate) => lines.push(format!("candidate    {candidate} (promoted)")),
        None => lines.push("candidate    (selection unavailable — daemon default)".to_string()),
    }
    if let Some(manifest) = manifest {
        lines.push(format!("manifest    v{}", u64_str(&manifest["format"])));
        lines.push(format!(
            "toolset     {}",
            str_of(&manifest["toolset"]["id"])
        ));
        for candidate in array(&manifest["candidates"]) {
            let sha = candidate["source"]["sha256"].as_str().map_or_else(
                || "-".to_string(),
                |s| format!("{}…", &s[..s.len().min(12)]),
            );
            lines.push(format!(
                "  {} source={} snapshot={}",
                str_of(&candidate["id"]),
                sha,
                str_of(&candidate["source"]["mode"])
            ));
        }
    }
    for note in notes {
        lines.push(format!("warning     {note}"));
    }
    lines.push("confirm with y — this submits to the contest".to_string());
    lines
}

/// `heuristic.submissions` → table rows
/// `[id, state, verdict, problem, candidate, official]` (mirrors
/// `render_heuristic_submissions`).
pub(crate) fn heuristic_submission_rows(list: &Value) -> Vec<Vec<String>> {
    array(&list["submissions"])
        .iter()
        .map(|s| {
            vec![
                str_of(&s["id"]),
                str_of(&s["state"]),
                s["verdict"].as_str().unwrap_or("-").to_string(),
                str_of(&s["problem"]),
                str_of(&s["candidate"]),
                s["official_id"].as_str().unwrap_or("-").to_string(),
            ]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn session_rows_maps_fields() {
        let list = json!({
            "sessions": [{
                "id": "s1",
                "kind": "algorithm",
                "phase": "started",
                "contest": {"slug": "abc351"},
                "workspace_root": "/tmp/ws"
            }]
        });
        let rows = session_rows(&list);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][0], "s1");
        assert_eq!(rows[0][3], "abc351");
        assert_eq!(rows[0][4], "/tmp/ws");
    }

    #[test]
    fn problem_rows_uses_task_and_dir() {
        let list = json!({
            "problems": [{
                "task": "abc351_a",
                "name": "A - ...",
                "dir": "a",
                "time_limit": "2 sec",
                "memory_limit": "1024 MB"
            }]
        });
        let rows = problem_rows(&list);
        assert_eq!(rows[0][0], "abc351_a");
        assert_eq!(rows[0][2], "a");
    }

    #[test]
    fn statement_lines_prefers_japanese() {
        let value = json!({
            "problem": "abc351_a",
            "name": "Task A",
            "contest": "abc351",
            "dir": "a",
            "url": "https://atcoder.jp/contests/abc351/tasks/abc351_a",
            "statements": [
                {"lang": "en", "sections": [{"title": "EN", "body_text": "english"}], "samples": []},
                {"lang": "ja", "sections": [{"title": "制約", "body_text": "日本語"}],
                 "samples": [{"input": "1\n", "output": "2\n"}]}
            ]
        });
        let lines = statement_lines(&value);
        let joined = lines
            .iter()
            .map(StmtLine::text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("lang        ja"));
        assert!(joined.contains("== 制約 =="));
        assert!(joined.contains("日本語"));
        assert!(joined.contains("Sample Input 1"));
        assert!(!joined.contains("english"));

        // Structure tags drive the statement styling in `ui.rs`.
        assert!(
            lines
                .iter()
                .any(|l| matches!(l, StmtLine::Section(t) if t == "== 制約 =="))
        );
        assert!(
            lines
                .iter()
                .any(|l| matches!(l, StmtLine::SampleLabel(t) if t == "Sample Input 1"))
        );
        assert!(
            lines
                .iter()
                .any(|l| matches!(l, StmtLine::SampleLabel(t) if t == "Sample Output 1"))
        );
    }

    #[test]
    fn test_case_rows_marks_failures() {
        let report = json!({
            "problem": "abc351_a",
            "cases": [
                {"name": "sample_1", "kind": "sample", "verdict": "CasePass",
                 "metrics": {"wall_time_ms": 12, "peak_rss_bytes": 1024}},
                {"name": "case_1", "kind": "file", "verdict": "CaseFail",
                 "comparison": {"matched": false, "first_diff": {"line": 3}},
                 "metrics": null}
            ]
        });
        let rows = test_case_rows(&report);
        assert_eq!(rows[0][2], "PASS");
        assert_eq!(rows[1][2], "FAIL(diff L3)");
        assert_eq!(rows[1][3], "-");
    }

    #[test]
    fn submission_lines_and_rows() {
        let status = json!({
            "submission": {
                "id": "sub1", "state": "final", "verdict": "AC",
                "official_id": "123", "problem": "abc351_a",
                "language_name": "Rust", "attempt_count": 1,
                "match_confidence": "high"
            }
        });
        let lines = submission_lines(&status);
        assert!(lines.iter().any(|l| l.contains("sub1")));
        assert!(lines.iter().any(|l| l.contains("AC")));

        let list = json!({"submissions": [{"id": "sub1", "state": "final",
            "verdict": "AC", "problem": "abc351_a", "language_name": "Rust",
            "byte_length": 100}]});
        assert_eq!(submission_rows(&list)[0][0], "sub1");
    }

    #[test]
    fn eval_status_lines_counts_trials() {
        let status = json!({
            "experiment": "exp1",
            "status": "running",
            "elapsed_ms": 1500,
            "counts": {"completed": 3, "failed": 1, "cancelled": 0,
                       "running": 2, "pending": 4, "total": 10},
            "run": {"phase": "evaluating"}
        });
        let lines = eval_status_lines(&status);
        let joined = lines.join("\n");
        assert!(joined.contains("3 completed"));
        assert!(joined.contains("10)"));
        assert!(joined.contains("evaluating"));
    }

    #[test]
    fn auth_lines_hints_anonymous() {
        let anon = json!({
            "state": "anonymous", "stored": false, "account": null,
            "expiry": null,
            "live": {"ok": false, "error": "unauthorized"},
            "reauth": "ac auth import"
        });
        let lines = auth_lines(&anon);
        assert!(lines.iter().any(|l| l.contains("ac auth import")));
    }

    // ------------------------------------------------------------------
    // Analysis screens (#158)
    // ------------------------------------------------------------------

    fn spec_report() -> Value {
        json!({
            "session": "s1",
            "problem": "a",
            "task": "abc351_a",
            "spec_path": "/ws/a/analysis/spec.json",
            "meta_path": "/ws/a/analysis/spec.meta.json",
            "meta": {
                "source": "https://atcoder.jp/contests/abc351/tasks/abc351_a",
                "fetched_at": 1_700_000_000_000i64,
                "content_hash": "abc123",
                "lang": "ja",
                "task": "abc351_a"
            },
            "spec": {
                "schema_version": "ac-spec/1",
                "problem": {"id": "abc351_a", "version": "1"},
                "language": "ja",
                "symbols": [
                    {"id": "N", "display": "N", "ty": "int"},
                    {"id": "A", "display": "A_i", "ty": "int"}
                ],
                "input": {"kind": "sequence", "items": [
                    {"kind": "scalar", "symbol": "N", "encoding": "integer"},
                    {"kind": "repeat", "count": "N", "index": "i",
                     "body": {"kind": "scalar", "symbol": "A", "encoding": "integer"}}
                ]},
                "constraints": [
                    {"kind": "compare", "lhs": "1", "op": "le", "rhs": "N"},
                    {"kind": "unknown", "note": "odd phrasing"}
                ],
                "output": {"lines": [{"text": "Yes"}], "repeat_count": null},
                "limits": {"time_ms": 2000, "memory_bytes": 1_073_741_824},
                "unparsed": [
                    {"section": "制約", "text": "weird line", "stage": "constraint",
                     "reason": "no rule matched"}
                ],
                "notes": []
            }
        })
    }

    #[test]
    fn spec_lines_shows_unparsed_and_unknown_constraints() {
        let lines = spec_lines(&spec_report());
        let joined = lines
            .iter()
            .map(SpecLine::text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("NO (1 unparsed)"));
        assert!(joined.contains("== unparsed (1) =="));
        assert!(joined.contains("weird line"));
        assert!(joined.contains("no rule matched"));
        assert!(joined.contains("1. 1 <= N"));
        assert!(joined.contains("unknown: odd phrasing"));
        assert!(joined.contains("repeat count=N"));
        // Unparsed items and unknown constraints carry the warning style.
        assert!(
            lines
                .iter()
                .any(|l| matches!(l, SpecLine::Warn(t) if t.contains("weird line")))
        );
        assert!(
            lines
                .iter()
                .any(|l| matches!(l, SpecLine::Warn(t) if t.contains("odd phrasing")))
        );
    }

    #[test]
    fn bound_lines_marks_empirical_derivation() {
        let report = json!({
            "name": "default",
            "cost": "N * M",
            "method": "layer1",
            "exact": false,
            "path": "/ws/a/analysis/bounds/default.json",
            "witness": {"N": "10", "M": "20"},
            "result": {
                "schema_version": "ac-analysis.bound-result/1",
                "subject": {"scope": "max"},
                "cost_kind": "abstract_steps",
                "value": {
                    "symbolic": {"expression": "N*M"},
                    "estimate": {"decimal": "7.8e6"},
                    "objective_witness": {"N": "100", "M": "1000"}
                },
                "derivation": "empirical",
                "domain": "worst_case",
                "termination": "proven_terminating",
                "coverage": {"kind": "complete"},
                "validation": "solver_validated",
                "optimization": "safe_upper_bound",
                "provenance": {"rule": {"id": "r", "version": "1"}},
                "assumptions": [
                    {"id": "a1", "tier": "tier2",
                     "predicate": {"kind": "reader_contract"},
                     "state": {"state": "eligible"}}
                ],
                "evidence": [{"kind": "solver_check", "summary": "lp solved"}],
                "unresolved": [{"kind": "constraint", "description": "sum bound"}]
            }
        });
        let lines = bound_lines(&report);
        let joined = lines
            .iter()
            .map(SpecLine::text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("derivation  empirical"));
        assert!(joined.contains("estimate    7.8e6"));
        assert!(joined.contains("N = 100"));
        assert!(joined.contains("reader_contract [eligible]"));
        assert!(joined.contains("sum bound"));
        // Every guarantee axis is Warn-styled for a non-sound derivation.
        for key in [
            "derivation",
            "domain",
            "termination",
            "coverage",
            "validation",
            "optimization",
            "cost_kind",
        ] {
            assert!(
                lines
                    .iter()
                    .any(|l| matches!(l, SpecLine::Warn(t) if t.contains(key))),
                "axis {key} must be a warning for empirical results"
            );
        }
    }

    #[test]
    fn bound_lines_sound_derivation_is_not_warned() {
        let report = json!({
            "name": "default", "cost": "N", "method": "layer1", "exact": true,
            "path": "/p",
            "result": {
                "subject": {"scope": "s"},
                "cost_kind": "iteration_count",
                "value": {"value": {"integer": "100"}},
                "derivation": "exact",
                "domain": "worst_case",
                "termination": "proven_terminating",
                "coverage": {"kind": "complete"},
                "validation": "checked_rules",
                "optimization": "exact_objective_max",
                "provenance": {"rule": {"id": "r", "version": "1"}}
            }
        });
        let lines = bound_lines(&report);
        let joined = lines
            .iter()
            .map(SpecLine::text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("value       100"));
        assert!(
            !lines
                .iter()
                .any(|l| matches!(l, SpecLine::Warn(t) if t.contains("derivation")))
        );
    }

    #[test]
    fn io_lines_renders_source_as_code() {
        let report = json!({
            "problem": "a", "task": "abc351_a", "style": "token",
            "std_only": true, "path": null, "written": false,
            "source": "use std::io;\n\nfn main() {}\n"
        });
        let lines = io_lines(&report);
        assert!(
            lines
                .iter()
                .any(|l| matches!(l, SpecLine::Meta(t) if t.contains("preview only")))
        );
        assert!(
            lines
                .iter()
                .any(|l| matches!(l, SpecLine::Code(t) if t == "fn main() {}"))
        );
    }

    // ------------------------------------------------------------------
    // Source-analysis screen (#201, RA2-4)
    // ------------------------------------------------------------------

    #[test]
    fn source_terminal_phases() {
        assert!(source_terminal("finished"));
        assert!(source_terminal("failed"));
        assert!(source_terminal("cancelled"));
        assert!(source_terminal("timed_out"));
        assert!(!source_terminal("running"));
        assert!(!source_terminal("unknown"));
    }

    #[test]
    fn source_status_lines_renders_progress_and_errors() {
        let running = json!({
            "run": "analysis-1", "status": "running", "problem": "a",
            "task": "abc351_a", "elapsed_ms": 1500, "error": null
        });
        let lines = source_status_lines(&running);
        let joined = lines
            .iter()
            .map(SpecLine::text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("analysis-1"));
        assert!(joined.contains("running"));
        assert!(joined.contains("1.500s"));

        // Charon absence is a run-level `failed` status; the error and
        // install hint must both be visible.
        let failed = json!({
            "run": "analysis-2", "status": "failed", "problem": "a",
            "task": null, "elapsed_ms": 10,
            "error": "static source analysis requires Charon, which is not installed: cargo install charon"
        });
        let lines = source_status_lines(&failed);
        assert!(
            lines
                .iter()
                .any(|l| matches!(l, SpecLine::Warn(t) if t.contains("requires Charon")))
        );
        assert!(
            lines
                .iter()
                .any(|l| matches!(l, SpecLine::Warn(t) if t.contains("install Charon")))
        );

        let cancelled = json!({
            "run": "analysis-3", "status": "cancelled", "problem": "a",
            "task": null, "elapsed_ms": 5, "error": "extraction cancelled"
        });
        let joined = source_status_lines(&cancelled)
            .iter()
            .map(SpecLine::text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("cancelled"));
        assert!(joined.contains("extraction cancelled"));
    }

    /// A `SourceAnalyzeReport` fixture exercising every rendered
    /// section: extraction provenance, binding mismatches/trip checks,
    /// I/O summaries + assumptions, bounds with evidence spans, and
    /// the program-errors/notes tail.
    fn source_report() -> Value {
        json!({
            "session": "s1",
            "problem": "a",
            "task": "abc351_a",
            "spec_path": "/ws/a/analysis/spec.json",
            "extraction": {
                "kind": "rustc:src/main.rs",
                "entry": "src/main.rs",
                "files": 2,
                "snapshot_digest": "abcdef0123456789abcdef0123456789",
                "charon_version": "0.1.331",
                "toolchain_version": "nightly-2026-11-25",
                "from_cache": true,
                "elapsed_ms": 42,
                "functions_lowered": 3,
                "functions_opaque_body": 1,
                "opaque_instructions": 2,
                "lowering_diagnostics": ["main: odd lowering"]
            },
            "binding": {
                "status": "partial",
                "bindings": [{"symbol": "N", "event": 1}],
                "mismatches": [{
                    "kind": "unexpected_consumption",
                    "detail": "over-read past spec tail",
                    "ir_span": {"file": 0, "start": {"line": 3, "column": 5},
                                "end": {"line": 3, "column": 9}}
                }],
                "trip_checks": [{
                    "instance": 1, "relation": "unverified",
                    "detail": "trip not verified against count N"
                }],
                "opaque_reads": 1,
                "writes": 2,
                "bulk_reads": 0,
                "evidence": [],
                "assumptions": [],
                "notes": ["cursor overflow; report partial"]
            },
            "io_summaries": [{
                "function": "main",
                "input_contracts": {"read_line": 2},
                "output_contracts": {"print": 1},
                "opaque_io": 1,
                "bulk_reads": 0,
                "token_consumes": 4,
                "line_consumes": 2,
                "byte_consumes": 0,
                "budget_exhausted": true
            }],
            "io_assumptions": [{
                "id": "a1", "tier": "environment_contract",
                "predicate": {"kind": "reader_contract"},
                "state": {"state": "eligible"}
            }],
            "bounds": [{
                "schema_version": "ac-analysis.bound-result/1",
                "subject": {"scope": "main"},
                "cost_kind": "iteration_count",
                "value": {
                    "symbolic": {"expression": "N"},
                    "upper": {"integer": "100"},
                    "objective_witness": {"N": "10"}
                },
                "derivation": "upper_bound",
                "domain": "worst_case",
                "termination": "proven_terminating",
                "coverage": {"kind": "partial", "covered": ["main"], "uncovered": ["helper"]},
                "validation": "solver_validated",
                "optimization": "safe_upper_bound",
                "provenance": {"rule": {"id": "r", "version": "1"}},
                "assumptions": [],
                "evidence": [{
                    "kind": "solver_check",
                    "summary": "lp solved",
                    "span": {"path": "src/main.rs",
                             "start": {"line": 2, "column": 7},
                             "end": {"line": 2, "column": 9}}
                }],
                "unresolved": [{"kind": "binding", "description": "helper unresolved"}]
            }],
            "program_errors": ["function 7: bad phi"],
            "notes": ["no entry trace; binding skipped"]
        })
    }

    #[test]
    fn source_context_lines_renders_every_section() {
        let lines = source_context_lines(&source_report());
        let joined = lines
            .iter()
            .map(SpecLine::text)
            .collect::<Vec<_>>()
            .join("\n");
        // Provenance header + extraction facts.
        assert!(joined.contains("abc351_a"));
        assert!(joined.contains("== extraction =="));
        assert!(joined.contains("charon      0.1.331"));
        assert!(joined.contains("cache       hit"));
        assert!(joined.contains("abcdef012345"));
        // Binding: non-matched status and every mismatch/trip check.
        assert!(joined.contains("== binding =="));
        assert!(joined.contains("unexpected_consumption"));
        assert!(joined.contains("over-read past spec tail"));
        assert!(joined.contains("trip #1: unverified"));
        assert!(joined.contains("cursor overflow"));
        // I/O contracts + open assumptions.
        assert!(joined.contains("== io contracts (1) =="));
        assert!(joined.contains("read_line=2"));
        assert!(joined.contains("budget exhausted"));
        assert!(joined.contains("reader_contract [eligible]"));
        // Tail: program errors and notes stay visible.
        assert!(joined.contains("== program errors (1) =="));
        assert!(joined.contains("bad phi"));
        assert!(joined.contains("note: no entry trace"));
        // The bounds browser owns `bounds`; the context pane never
        // dumps per-bound detail.
        assert!(!joined.contains("== bound"));
        assert!(!joined.contains("upper       100"));

        // Warnings carry the styling contract: mismatches, unverified
        // trips, budget exhaustion, unresolved items, open assumptions.
        for needle in [
            "over-read past spec tail",
            "trip #1",
            "budget exhausted",
            "reader_contract",
            "bad phi",
        ] {
            assert!(
                lines
                    .iter()
                    .any(|l| matches!(l, SpecLine::Warn(t) if t.contains(needle))),
                "{needle} must be Warn-styled"
            );
        }
    }

    #[test]
    fn source_bound_entries_render_summary_and_detail() {
        let report = source_report();
        let entries = source_bound_entries(
            &report,
            bound_display::BoundClassFilter::All,
            bound_display::BoundSort::Report,
        );
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.index, 0);
        assert_eq!(entry.summary.scope, "main");
        assert_eq!(entry.summary.class, bound_display::BoundClass::Time);
        assert_eq!(entry.summary.endpoints, "≤ 100");

        // Summary row: scope, cost+class, derivation, endpoints, flags.
        let rows = source_bound_rows(&entries);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][0], "1");
        assert_eq!(rows[0][1], "main");
        assert_eq!(rows[0][2], "iteration_count (time)");
        assert_eq!(rows[0][3], "upper_bound");
        assert_eq!(rows[0][4], "≤ 100");
        assert!(rows[0][5].contains("partial coverage"));

        // Detail: scope/cost header → axes → expression → endpoints →
        // witness → evidence span → unresolved.
        let lines = source_bound_detail_lines(entry);
        let joined = lines
            .iter()
            .map(SpecLine::text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("== bound #1 — main =="));
        assert!(joined.contains("cost        iteration_count (time)"));
        assert!(joined.contains("derivation  upper_bound"));
        assert!(joined.contains("coverage    partial (covered=1, uncovered=1)"));
        assert!(joined.contains("expr        N"));
        assert!(joined.contains("upper       100"));
        assert!(joined.contains("N = 10"));
        assert!(joined.contains("src/main.rs:2:7"));
        assert!(joined.contains("helper unresolved"));
        assert!(
            lines
                .iter()
                .any(|l| matches!(l, SpecLine::Warn(t) if t.contains("helper unresolved")))
        );
    }

    #[test]
    fn source_bound_entries_filter_and_sort() {
        // Three bounds across the time/space/other axes plus an
        // `Unknown` result: the filter must separate them and the
        // cost-kind sort must group by class without losing the
        // original indices.
        let bound = |scope: &str, kind: Value, endpoint: Option<(&str, &str)>| {
            let mut value = json!({
                "symbolic": {"expression": "arg0", "variables": ["arg0"]}
            });
            if let Some((field, text)) = endpoint {
                value[field] = json!({"integer": text});
            }
            json!({
                "subject": {"scope": scope},
                "cost_kind": kind,
                "value": value,
                "derivation": if endpoint.is_some() {
                    if endpoint.is_some_and(|(f, _)| f == "lower") {
                        "lower_bound"
                    } else {
                        "upper_bound"
                    }
                } else {
                    "unknown"
                },
                "domain": "worst_case",
                "termination": "proven_terminating",
                "coverage": {"kind": "complete"},
                "validation": "unverified",
                "optimization": "not_applicable",
                "assumptions": [],
                "evidence": [],
                "unresolved": []
            })
        };
        let report = json!({
            "bounds": [
                bound("fn_b", json!("bytes_peak"), Some(("lower", "64"))),
                bound("fn_a", json!("iteration_count"), Some(("upper", "100"))),
                bound("fn_c", json!("aggregate_cardinality"), None),
                bound("fn_d", json!({"custom": "weird_cost"}), None)
            ]
        });

        // Report order is preserved by default.
        let entries = source_bound_entries(
            &report,
            bound_display::BoundClassFilter::All,
            bound_display::BoundSort::Report,
        );
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].summary.scope, "fn_b");
        assert_eq!(entries[0].summary.class, bound_display::BoundClass::Space);
        assert_eq!(entries[3].summary.class, bound_display::BoundClass::Other);
        assert_eq!(entries[3].summary.endpoints, "unknown");
        assert!(entries[3].summary.flags.contains(&"unknown".to_string()));

        // The space filter keeps only bytes_peak; lower-bound-only is
        // flagged honestly (no space upper bound).
        let space = source_bound_entries(
            &report,
            bound_display::BoundClassFilter::Space,
            bound_display::BoundSort::Report,
        );
        assert_eq!(space.len(), 1);
        assert_eq!(space[0].summary.scope, "fn_b");
        assert!(
            space[0]
                .summary
                .flags
                .iter()
                .any(|f| f.contains("lower bound only"))
        );

        // Cost-kind sort groups time → space → other; original indices
        // still point at the daemon's emission order.
        let sorted = source_bound_entries(
            &report,
            bound_display::BoundClassFilter::All,
            bound_display::BoundSort::CostKind,
        );
        let classes: Vec<bound_display::BoundClass> =
            sorted.iter().map(|e| e.summary.class).collect();
        assert_eq!(
            classes,
            vec![
                bound_display::BoundClass::Time,
                bound_display::BoundClass::Space,
                bound_display::BoundClass::Other,
                bound_display::BoundClass::Other
            ]
        );
        assert_eq!(sorted[0].index, 1);
        assert_eq!(sorted[1].index, 0);

        // Program-derived-only variables are flagged spec-unverified.
        assert!(
            sorted[0]
                .summary
                .flags
                .iter()
                .any(|f| f.contains("spec link unverified"))
        );
    }

    #[test]
    fn source_context_lines_handles_empty_program() {
        // `binding: null` (no entry trace) and empty bounds must still
        // render the provenance and notes honestly.
        let report = json!({
            "problem": "a", "task": null, "spec_path": "/p/spec.json",
            "extraction": {"kind": "cargo", "files": 1},
            "binding": null,
            "io_summaries": [], "io_assumptions": [],
            "bounds": [], "program_errors": [],
            "notes": ["program IR contains no functions; binding skipped"]
        });
        let joined = source_context_lines(&report)
            .iter()
            .map(SpecLine::text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("none (no entry trace)"));
        assert!(joined.contains("program IR contains no functions"));
        assert!(
            source_bound_entries(
                &report,
                bound_display::BoundClassFilter::All,
                bound_display::BoundSort::Report
            )
            .is_empty()
        );
    }
}
