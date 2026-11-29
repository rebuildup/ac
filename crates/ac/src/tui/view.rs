//! Pure view-model builders for the TUI: daemon JSON in, display rows
//! and text lines out. No terminal or IPC types appear here so the
//! mapping stays unit-testable; `ui.rs` renders the results.
//!
//! Field names mirror the human renderers in `crate::cli` — both read
//! the same daemon documents, so the TUI shows the same contract the
//! CLI prints.

use serde_json::Value;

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

/// `contest.list` → table rows `[id, name, starts, duration, rated]`.
pub(crate) fn contest_rows(list: &Value) -> Vec<Vec<String>> {
    array(&list["contests"])
        .iter()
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
    #[cfg(test)]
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
        lines.push("hint: run `ac auth import` to authenticate".to_string());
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
}
