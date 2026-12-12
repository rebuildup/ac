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

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// `session.list` → table rows `[id, kind, phase, contest, workspace]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StmtLine {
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
            Self::Section(text) | Self::SampleLabel(text) | Self::Body(text) => text,
        }
    }
}

/// One expandable entry in the statement overview (#504): a problem
/// section or an official sample. The overview always shows `header`
/// plus a one-line `summary`; the full `body` lives behind the detail
/// expansion so narrow terminals never render the whole statement.
#[derive(Clone, Debug)]
pub(crate) struct StmtEntry {
    /// Header row (`== title ==` or `Sample N`).
    pub header: StmtLine,
    /// Collapsed preview line (first body line / sample sizes).
    pub summary: Option<String>,
    /// Full body lines revealed by the detail overlay.
    pub body: Vec<StmtLine>,
}

/// First `max` chars of `text` with an ellipsis when truncated —
/// collapsed-overview previews stay single-line regardless of body.
fn preview(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// Flattens a `problem.get` payload into overview entries: one per
/// statement section, then one per official sample. Order is
/// deterministic — the same list backs the overview rows, the detail
/// overlay index and tests.
pub(crate) fn statement_entries(value: &Value) -> Vec<StmtEntry> {
    let mut entries = Vec::new();
    let statements = array(&value["statements"]);
    // `array` borrows through `value`, so index into the slice rather
    // than holding a reference to a temporary.
    let selected_index = statements
        .iter()
        .position(|s| {
            s["lang"]
                .as_str()
                .is_some_and(|lang| lang.eq_ignore_ascii_case("ja"))
        })
        .or(if statements.is_empty() { None } else { Some(0) });
    let Some(statement) = selected_index.map(|i| &statements[i]) else {
        return entries;
    };
    for section in array(&statement["sections"]) {
        let body: Vec<StmtLine> = section["body_text"]
            .as_str()
            .map(|text| text.lines().map(|l| StmtLine::Body(l.to_owned())).collect())
            .unwrap_or_default();
        let total = body.len();
        let first = body
            .iter()
            .map(|l| l.text().trim())
            .find(|t| !t.is_empty())
            .map(|t| {
                if total > 1 {
                    format!("{} · {total} lines", preview(t, 64))
                } else {
                    preview(t, 72)
                }
            });
        entries.push(StmtEntry {
            header: StmtLine::Section(format!("== {} ==", str_of(&section["title"]))),
            summary: first,
            body,
        });
    }
    for (index, sample) in array(&statement["samples"]).iter().enumerate() {
        let n = index + 1;
        let input_lines: Vec<&str> = sample["input"].as_str().unwrap_or("").lines().collect();
        let output_lines: Vec<&str> = sample["output"].as_str().unwrap_or("").lines().collect();
        let mut body = vec![StmtLine::SampleLabel(format!("Sample Input {n}"))];
        body.extend(input_lines.iter().map(|l| StmtLine::Body((*l).to_owned())));
        body.push(StmtLine::SampleLabel(format!("Sample Output {n}")));
        body.extend(output_lines.iter().map(|l| StmtLine::Body((*l).to_owned())));
        entries.push(StmtEntry {
            header: StmtLine::SampleLabel(format!("Sample {n}")),
            summary: Some(format!(
                "input {} lines · output {} lines",
                input_lines.len(),
                output_lines.len()
            )),
            body,
        });
    }
    entries
}

/// `algorithm.test` → header lines plus the case table and a per-case
/// detail for `selected` (index into `cases`).
pub(crate) fn test_header_lines(report: &Value) -> Vec<String> {
    // VR05: header stays compact so the case list and detail get room at
    // 80x24 — problem, one merged profile/limits line, build status.
    // Pass/fail counts render once as the accent summary label.
    let mut lines = vec![
        format!(
            "problem      {}{}",
            str_of(&report["problem"]),
            report["task"]
                .as_str()
                .map_or_else(String::new, |t| { format!(" ({t})") })
        ),
        format!(
            "profile      {} ({}, {}) · {}ms / {} ({})",
            str_of(&report["profile"]["id"]),
            str_of(&report["profile"]["origin"]),
            if report["profile"]["workspace_build"].as_bool() == Some(true) {
                "workspace build"
            } else {
                "judge profile"
            },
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
    for warning in array(&report["warnings"]).iter().filter_map(Value::as_str) {
        lines.push(format!("warning: {warning}"));
    }
    lines
}

/// Short verdict codes for the case table (VR05): the column is narrow,
/// so `ERROR(TimeLimit)`-style labels truncated; WA/RE/TLE/CE/MLE map
/// one-to-one onto the official judge vocabulary.
fn verdict_label(verdict: &str) -> &'static str {
    match verdict {
        "CasePass" => "PASS",
        "ExecutionPass" => "EXEC",
        "CaseFail" => "WA",
        _ => "ERR",
    }
}

/// `LocalFailure` wire name → short code; unknown kinds stay `ERR`.
/// The enum serializes `PascalCase` (`TimeLimit`), matching
/// `ac_algorithm::verdict::LocalFailure`.
fn failure_code(failure: &Value) -> &'static str {
    match failure.as_str().unwrap_or("") {
        "Compile" => "CE",
        "Runtime" => "RE",
        "TimeLimit" => "TLE",
        "MemoryLimit" => "MLE",
        "OutputLimit" => "OLE",
        "Cancelled" => "CANCEL",
        _ => "ERR",
    }
}

fn failure_label(failure: &Value) -> String {
    match failure.as_str().unwrap_or("") {
        "Compile" => "compile error".to_owned(),
        "Runtime" => "runtime error".to_owned(),
        "TimeLimit" => "time limit".to_owned(),
        "MemoryLimit" => "memory limit".to_owned(),
        "OutputLimit" => "output limit".to_owned(),
        "Cancelled" => "cancelled".to_owned(),
        "Harness" => "harness error".to_owned(),
        other => other.to_owned(),
    }
}

/// Case-table rows `[name, kind, result, time/rss]` for `algorithm.test`.
pub(crate) fn test_case_rows(report: &Value) -> Vec<Vec<String>> {
    array(&report["cases"])
        .iter()
        .map(|case| {
            let verdict = case["verdict"].as_str().unwrap_or("Error");
            let mut result = verdict_label(verdict).to_string();
            if verdict == "Error" {
                result = failure_code(&case["failure"]).to_string();
            }
            if case["comparison"]["matched"].as_bool() == Some(false)
                && let Some(line) = case["comparison"]["first_diff"]["line"].as_u64()
            {
                result = format!("{result}(dL{line})");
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
            format!(
                "{} ({})",
                failure_code(&case["failure"]),
                failure_label(&case["failure"])
            )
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
            lines.push(format!("- {}", expected.trim_end()));
        }
        if let Some(actual) = diff["actual"].as_str() {
            lines.push(format!("+ {}", actual.trim_end()));
        }
    }
    lines.push(format!("failure     {}", str_of(&case["message"])));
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

/// One styled line of the analysis screens. The variant tells the
/// feature view which semantic token to apply.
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
        Some("blocked") => {
            lines.push(SpecLine::Body(
                "blocked — install the missing tool, then press r to retry".to_string(),
            ));
        }
        _ => {}
    }
    lines
}

/// `source.analyze.state` document → automation/pipeline header lines
/// (VR06): spec readiness, the durable automation record, source-hash
/// freshness, and the recorded generation's live status. The embedded
/// `run` status doc renders through [`source_status_lines`] by the
/// caller once adopted into the status cache.
pub(crate) fn source_state_lines(state: &Value) -> Vec<SpecLine> {
    let mut lines = Vec::new();
    lines.push(spec_meta(
        "spec",
        if state["spec_ready"].as_bool() == Some(true) {
            "ready".to_string()
        } else {
            "missing — auto spec.build on problem select".to_string()
        },
    ));
    // The daemon reconciles hash freshness with the live run phase into
    // `analysis` (fresh/stale/running/queued/failed/…). Fall back to the
    // raw `fresh` flag for older daemons.
    let analysis = state["analysis"].as_str().map(str::to_owned).or_else(|| {
        state["fresh"].as_bool().map(|fresh| {
            if fresh {
                "fresh".to_owned()
            } else {
                "stale".to_owned()
            }
        })
    });
    match analysis.as_deref() {
        Some("fresh") => lines.push(spec_meta("analysis", "fresh".to_string())),
        Some("stale") => lines.push(SpecLine::Warn(
            "analysis  stale — source changed since the recorded run".to_string(),
        )),
        Some(state_name @ ("running" | "queued")) => {
            lines.push(spec_meta("analysis", format!("{state_name}…")));
        }
        Some(state_name @ ("failed" | "blocked" | "cancelled" | "timed_out")) => {
            lines.push(SpecLine::Warn(format!("analysis  {state_name}")));
        }
        Some("none") | None => {}
        Some(other) => lines.push(spec_meta("analysis", other.to_string())),
    }
    let Some(automation) = state["automation"].as_object() else {
        lines.push(SpecLine::Body(
            "automation  none — no analysis generation recorded yet".to_string(),
        ));
        return lines;
    };
    let generation = automation["analysis_run"].as_str().unwrap_or("-");
    let generation = if generation.len() > 20 {
        format!("{}…", &generation[..20])
    } else {
        generation.to_string()
    };
    let recorded = automation["analysis_state"].as_str().unwrap_or("unknown");
    let line = format!("automation  {recorded} · run {generation}");
    lines.push(if matches!(recorded, "failed" | "blocked" | "timed_out") {
        SpecLine::Warn(line)
    } else {
        SpecLine::Meta(line)
    });
    lines
}

/// Top-level per-resource conclusions for the `main` scope (VR06):
/// the finished report's bounds grouped onto the time/space axes so
/// the reader sees "does it fit" before the per-bound detail table.
/// Honesty flags ride along — a conditional or unknown conclusion is
/// labeled, never smoothed over.
pub(crate) fn source_conclusion_lines(report: &Value) -> Vec<SpecLine> {
    // I-19 fit verdicts lead: the `ac-fit` assessment is the per-resource
    // answer; the bound cells below are the evidence behind it. Reports
    // predating the contract carry no `fit` object and render bounds only.
    let mut fit_lines: Vec<SpecLine> = Vec::new();
    let fit = &report["fit"];
    if fit.is_object() {
        for (axis, key) in [("time", "time"), ("memory", "memory")] {
            let verdict = fit[key]["verdict"].as_str();
            let Some(verdict) = verdict else { continue };
            let limit_text = fit[key]["limit"]["value"].as_u64().map(|v| {
                if key == "time" {
                    format!("{v} ms")
                } else {
                    crate::cli::format_bytes(v)
                }
            });
            let origin = fit[key]["limit"]["origin"].as_str().unwrap_or("?");
            let mut cell = format!("fit {verdict}");
            if let Some(limit) = limit_text {
                let _ = write!(cell, " · limit {limit} ({origin})");
            }
            fit_lines.push(match verdict {
                "guaranteed_exceeds" | "measured_exceeds" | "estimated_concern" => {
                    SpecLine::Warn(format!("{axis:<9} {cell}"))
                }
                _ => SpecLine::Body(format!("{axis:<9} {cell}")),
            });
        }
    }

    let mut time: Vec<String> = Vec::new();
    let mut space: Vec<String> = Vec::new();
    let mut other: Vec<String> = Vec::new();
    for bound in array(&report["bounds"]) {
        let scope = bound["subject"]["scope"].as_str().unwrap_or("");
        if !scope.contains("main") {
            continue;
        }
        let summary = bound_display::bound_summary(bound);
        let mut cell = format!("{} {}", summary.cost_kind, summary.endpoints);
        if !summary.flags.is_empty() {
            let _ = write!(cell, " ({})", summary.flags.join("; "));
        }
        match summary.class {
            bound_display::BoundClass::Time => time.push(cell),
            bound_display::BoundClass::Space => space.push(cell),
            bound_display::BoundClass::Other => other.push(cell),
        }
    }
    if time.is_empty() && space.is_empty() && other.is_empty() && fit_lines.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![
        SpecLine::Body(String::new()),
        SpecLine::Section("== conclusion — main scope ==".to_string()),
    ];
    lines.extend(fit_lines);
    // One cell per line: joining cells on a single axis row overflowed
    // narrow terminals and fused unrelated bounds into unreadable text
    // (review-3 source-stale readability defect).
    for (axis, cells) in [("time", time), ("memory", space), ("other", other)] {
        for (i, cell) in cells.iter().enumerate() {
            let prefix = if i == 0 {
                format!("{axis:<9}")
            } else {
                " ".repeat(9)
            };
            lines.push(SpecLine::Body(format!("{prefix} {cell}")));
        }
    }
    lines
}

/// Compact extraction provenance for the report header (VR06 re-review):
/// the full `== extraction ==` section only renders in the detail pane
/// when no bounds exist, so the charon/toolchain/snapshot identity a
/// reviewer needs stays invisible on successful runs. One meta line
/// carries the same facts.
pub(crate) fn source_extraction_summary(report: &Value) -> Option<SpecLine> {
    let extraction = &report["extraction"];
    if extraction.is_null() {
        return None;
    }
    let digest = str_of(&extraction["snapshot_digest"]);
    let digest = if digest.len() > 12 {
        format!("{}…", &digest[..12])
    } else {
        digest
    };
    let cache = if extraction["from_cache"].as_bool() == Some(true) {
        "cache hit"
    } else {
        "cache miss"
    };
    Some(spec_meta(
        "extract",
        format!(
            "{} · {} · snapshot {} · {}",
            str_of(&extraction["charon_version"]),
            str_of(&extraction["toolchain_version"]),
            digest,
            cache
        ),
    ))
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
    lines.extend(source_type_lines(report));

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

/// I-18 type candidates (`ac-fit` `TypeCandidates`) of a
/// `SourceAnalyzeReport`: one line per symbol with its suggested Rust
/// types, then the caveats — unverified range sides, withheld
/// candidates, and the no-overflow-guarantee note are warnings, never
/// folded away.
fn source_type_lines(report: &Value) -> Vec<SpecLine> {
    let candidates = array(&report["type_candidates"]);
    if candidates.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![
        SpecLine::Body(String::new()),
        SpecLine::Section(format!("== type candidates ({}) ==", candidates.len())),
    ];
    for candidate in candidates {
        let tys = array(&candidate["suggestions"])
            .iter()
            .filter_map(|s| s["ty"].as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let tys = if tys.is_empty() {
            "(none)".to_owned()
        } else {
            tys
        };
        let range = candidate["range"].as_object().map(|r| {
            let lo = r["lo"].as_str().unwrap_or("-∞");
            let hi = r["hi"].as_str().unwrap_or("+∞");
            format!(" [{lo}, {hi}]")
        });
        lines.push(SpecLine::Body(format!(
            "  {}{} ({}): {}",
            str_of(&candidate["display"]),
            range.unwrap_or_default(),
            str_of(&candidate["declared"]),
            tys
        )));
        for note in array(&candidate["notes"]).iter().filter_map(Value::as_str) {
            lines.push(SpecLine::Warn(format!("    note: {note}")));
        }
    }
    lines
}

// ---------------------------------------------------------------------------
// AHC (heuristic) flow views (#240)
// ---------------------------------------------------------------------------

/// Heuristic Home launcher action labels, in row order (matches
/// [`super::heuristic_home_action`]).
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn statement_entries_prefers_japanese() {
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
        let entries = statement_entries(&value);
        assert_eq!(entries.len(), 2);
        // Section entry: header + collapsed preview + full body.
        assert!(matches!(&entries[0].header, StmtLine::Section(t) if t == "== 制約 =="));
        assert_eq!(entries[0].summary.as_deref(), Some("日本語"));
        assert!(
            entries[0]
                .body
                .iter()
                .any(|l| matches!(l, StmtLine::Body(t) if t == "日本語"))
        );
        // Sample entry keeps input/output structure behind expansion.
        assert!(matches!(&entries[1].header, StmtLine::SampleLabel(t) if t == "Sample 1"));
        assert_eq!(
            entries[1].summary.as_deref(),
            Some("input 1 lines · output 1 lines")
        );
        let joined = entries[1]
            .body
            .iter()
            .map(StmtLine::text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("Sample Input 1"));
        assert!(joined.contains("Sample Output 1"));
        // The en statement never leaks into the overview.
        assert!(!joined.contains("english"));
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
        assert_eq!(rows[1][2], "WA(dL3)");
        assert_eq!(rows[1][3], "-");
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
