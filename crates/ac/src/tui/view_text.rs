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

/// How the Tests section colors its verdict line (#532): comparison
/// passes and execution-only passes are different claims, and an
/// execution-checks-only run must not read as an all-pass success.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TestOutcome {
    /// Every attempted case passed at least one pass kind and at least
    /// one comparison pass exists.
    Pass,
    /// All cases passed but none had expected output to compare —
    /// execution checks only, never a comparison verdict.
    ExecOnly,
    /// At least one case failed or errored, or passes do not cover the
    /// attempted set.
    Fail,
}

/// Verdict summary for the Tests section (#532): `total cases` with
/// comparison `pass`, execution-only `exec`, `fail` and `err` counts
/// kept distinct, plus peak `max` time and memory. Width-aware: zero
/// counts drop first, then a compact `p/e/f/x` form, so narrow widths
/// never tail-truncate the measured values. `None` when there is no
/// summary to show (build failure, zero cases, missing report) — the
/// caller owns those states.
pub(crate) fn test_summary_line(report: &Value, width: usize) -> Option<(String, TestOutcome)> {
    let summary = &report["summary"];
    if summary.is_null() || report["build"]["ok"].as_bool() == Some(false) {
        return None;
    }
    let total = summary["total"].as_u64().unwrap_or(0);
    if total == 0 {
        return None;
    }
    let case_pass = summary["case_pass"].as_u64().unwrap_or(0);
    let exec_pass = summary["execution_pass"].as_u64().unwrap_or(0);
    let case_fail = summary["case_fail"].as_u64().unwrap_or(0);
    let errors = summary["error"].as_u64().unwrap_or(0);
    let max_ms = summary["max_wall_time_ms"].as_u64().unwrap_or(0);
    let max_rss = crate::cli::format_bytes(summary["max_peak_rss_bytes"].as_u64().unwrap_or(0));
    let outcome = if case_pass + exec_pass != total || case_fail + errors > 0 {
        TestOutcome::Fail
    } else if case_pass == 0 {
        TestOutcome::ExecOnly
    } else {
        TestOutcome::Pass
    };
    let metrics = format!("max {max_ms}ms · {max_rss}");
    let fits = |text: &str| unicode_width::UnicodeWidthStr::width(text) <= width;
    let full = format!(
        "{total} cases · {case_pass} pass · {exec_pass} exec · {case_fail} fail · {errors} err · {metrics}"
    );
    if fits(&full) {
        return Some((full, outcome));
    }
    // Drop zero-count parts before touching the measured values.
    let mut parts = vec![format!("{total} cases"), format!("{case_pass} pass")];
    if exec_pass > 0 {
        parts.push(format!("{exec_pass} exec"));
    }
    if case_fail > 0 {
        parts.push(format!("{case_fail} fail"));
    }
    if errors > 0 {
        parts.push(format!("{errors} err"));
    }
    parts.push(metrics.clone());
    let trimmed = parts.join(" · ");
    if fits(&trimmed) {
        return Some((trimmed, outcome));
    }
    // Compact form keeps the pass/exec/fail/err distinction in codes:
    // `9p 1e 1f 1x` = pass/exec/fail/error counts.
    let compact =
        format!("{total} cases · {case_pass}p {exec_pass}e {case_fail}f {errors}x · {metrics}");
    Some((truncate_cells(&compact, width), outcome))
}

/// Grapheme-safe cell truncation for the compact summary fallback —
/// mirrors `ui::width::truncate` without pulling the renderer into the
/// view-model layer.
fn truncate_cells(text: &str, max: usize) -> String {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    if UnicodeWidthStr::width(text) <= max {
        return text.to_owned();
    }
    let budget = max.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    for cluster in text.graphemes(true) {
        let w = UnicodeWidthStr::width(cluster);
        if used + w > budget {
            break;
        }
        out.push_str(cluster);
        used += w;
    }
    out.push('…');
    out
}

/// Failing/erroring case names for the priority line under the verdict
/// summary (#532): `fails case-07 WA(dL3) · case-09 TLE`. `None` when
/// every case passed — a clean run adds no noise line.
pub(crate) fn test_failure_line(report: &Value) -> Option<String> {
    let mut parts = Vec::new();
    for case in array(&report["cases"]) {
        let verdict = case["verdict"].as_str().unwrap_or("Error");
        if verdict != "CaseFail" && verdict != "Error" {
            continue;
        }
        let code = if verdict == "Error" {
            failure_code(&case["failure"])
        } else {
            verdict_label(verdict)
        };
        let mut cell = format!("{} {code}", str_of(&case["name"]));
        if case["comparison"]["matched"].as_bool() == Some(false)
            && let Some(line) = case["comparison"]["first_diff"]["line"].as_u64()
        {
            cell = format!("{} {code}(dL{line})", str_of(&case["name"]));
        }
        parts.push(cell);
    }
    (!parts.is_empty()).then(|| format!("fails {}", parts.join(" · ")))
}

/// Compact build/profile/limits meta line for the Tests section
/// (#532): management chrome demoted behind the verdict summary —
/// `ac-local/default · lim 2000ms / 1.0GiB · build ok 812ms`.
pub(crate) fn test_meta_line(report: &Value) -> String {
    let profile = str_of(&report["profile"]["id"]);
    let time = u64_str(&report["limits"]["time_limit_ms"]);
    let memory = report["limits"]["memory_limit_bytes"]
        .as_u64()
        .map_or_else(|| "-".to_string(), crate::cli::format_bytes);
    let build = &report["build"];
    let build_text = if build["ok"].as_bool() == Some(true) {
        format!("build ok {}ms", u64_str(&build["wall_time_ms"]))
    } else {
        "build FAILED".to_owned()
    };
    format!("{profile} · lim {time}ms / {memory} · {build_text}")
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
        "compare" => compare_text(constraint),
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
            // `custom` predicates carry their real name in `name=` —
            // lead with it instead of the wire kind.
            let mut name = predicate["name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .map_or_else(
                    || predicate["kind"].as_str().unwrap_or("?").to_string(),
                    str::to_string,
                );
            for (key, value) in predicate.as_object().into_iter().flatten() {
                if !matches!(key.as_str(), "kind" | "name") {
                    let _ = write!(name, " {key}={}", str_of(value));
                }
            }
            let target = str_of(&constraint["target"]);
            let args = array(&constraint["args"]).len();
            // `args=0` carries no information for a global predicate —
            // only a real argument count is worth a row (#532).
            let suffix = if args == 0 {
                String::new()
            } else {
                format!(" args={args}")
            };
            // A missing target renders as `-`; don't print `on -`.
            if target == "-" {
                format!("{name}{suffix}")
            } else {
                format!("{name} on {target}{suffix}")
            }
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

/// Legacy canonical keys embed typed markers inside variable names —
/// `A_var:i`, `A_int:1`, `A_{var:i,var:j}` — because subscripts were
/// serialized with [`Expr::key`](https://docs.rs) instead of a bare
/// display form. Spec payloads extracted before that fix keep the old
/// spelling; render them as `A_i`, `A_1`, `A_{i,j}` here so cached
/// specs stay readable (#532).
fn humanize_var_name(name: &str) -> String {
    const KINDS: [&str; 5] = ["var", "int", "float", "str", "bool"];
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(pos) = rest.find(':') {
        // The marker is `<sep>kind:` where sep is `_`, `{` or `,` and
        // kind is a typed-term prefix; the kind word sits immediately
        // before the colon.
        let kind_start = rest[..pos]
            .rfind(|c: char| !c.is_ascii_alphabetic())
            .map_or(0, |i| i + 1);
        let kind = &rest[kind_start..pos];
        let sep = kind_start
            .checked_sub(1)
            .map(|i| rest.as_bytes()[i])
            .filter(|b| matches!(b, b'_' | b'{' | b','));
        match sep {
            Some(sep) if KINDS.contains(&kind) => {
                out.push_str(&rest[..kind_start - 1]);
                out.push(sep as char);
                rest = &rest[pos + 1..];
            }
            _ => {
                out.push_str(&rest[..=pos]);
                rest = &rest[pos + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Display text for one side of a `compare` node. Typed terms
/// (`int:1`, `var:A`) render as their payload so bounds read
/// `1 <= A <= 100` instead of `int:1 <= var:A`.
fn term_text(term: &Value) -> String {
    let raw = str_of(term);
    match raw.split_once(':') {
        Some((kind, rest))
            if matches!(kind, "int" | "float" | "var" | "str" | "bool") && !rest.is_empty() =>
        {
            if kind == "var" {
                humanize_var_name(rest)
            } else {
                rest.to_owned()
            }
        }
        _ => raw,
    }
}

/// `lhs op rhs` for a `compare` node, with typed-term payloads.
fn compare_text(constraint: &Value) -> String {
    format!(
        "{} {} {}",
        term_text(&constraint["lhs"]),
        rel_op_symbol(constraint["op"].as_str().unwrap_or("?")),
        term_text(&constraint["rhs"])
    )
}

/// Which side of a bound a variable sits on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BoundSide {
    /// `lo <= var` — a lower bound on `var`.
    Lower,
    /// `var <= hi` — an upper bound on `var`.
    Upper,
}

/// One variable's collected bounds inside a conjunction.
#[derive(Default)]
struct BoundGroup {
    var: String,
    lower: Option<(String, bool)>,
    upper: Option<(String, bool)>,
    /// Compares that did not fit the lower/upper pair (second bound on
    /// the same side, equalities) — rendered as ordinary compare rows.
    extra: Vec<SpecLine>,
}

/// A compare term read for bound grouping: `(is_variable, display)`.
/// Typed terms (`var:`, `int:`, `float:`) declare their role; untyped
/// terms fall back to a numeric check — `1 <= N` still groups.
fn bound_term(term: &Value) -> Option<(bool, String)> {
    let raw = term.as_str()?;
    if let Some((kind, rest)) = raw.split_once(':') {
        return match kind {
            "var" if !rest.is_empty() => Some((true, humanize_var_name(rest))),
            "int" | "float" if !rest.is_empty() => Some((false, rest.to_owned())),
            _ => None,
        };
    }
    if raw.trim().is_empty() {
        return None;
    }
    Some((
        raw.trim().parse::<f64>().is_err(),
        humanize_var_name(raw.trim()),
    ))
}

fn flip_op(op: &str) -> Option<&'static str> {
    match op {
        "le" => Some("ge"),
        "lt" => Some("gt"),
        "ge" => Some("le"),
        "gt" => Some("lt"),
        "eq" => Some("eq"),
        "ne" => Some("ne"),
        _ => None,
    }
}

/// A `compare` node read as a bound on one variable:
/// `(var, side, value, strict)`. `None` for non-compares, var-to-var or
/// literal-to-literal comparisons, and unsupported operators — those
/// stay ordinary compare rows.
fn compare_bound(constraint: &Value) -> Option<(String, BoundSide, String, bool)> {
    if constraint["kind"].as_str() != Some("compare") {
        return None;
    }
    let (lhs_var, lhs) = bound_term(&constraint["lhs"])?;
    let (rhs_var, rhs) = bound_term(&constraint["rhs"])?;
    if lhs_var == rhs_var {
        return None;
    }
    let op = constraint["op"].as_str()?;
    // Normalize to `var OP literal`; a literal on the left flips the op.
    let (var, literal, op) = if lhs_var {
        (lhs, rhs, op)
    } else {
        (rhs, lhs, flip_op(op)?)
    };
    let strict = matches!(op, "lt" | "gt");
    match op {
        "le" | "lt" => Some((var, BoundSide::Upper, literal, strict)),
        "ge" | "gt" => Some((var, BoundSide::Lower, literal, strict)),
        _ => None,
    }
}

/// `and` nodes are transparent conjunctions — flatten nested `and`s so
/// bounds on the same variable can merge across them.
fn flatten_and<'a>(node: &'a Value, leaves: &mut Vec<&'a Value>) {
    if node["kind"].as_str() == Some("and") {
        for item in array(&node["items"]) {
            flatten_and(item, leaves);
        }
    } else {
        leaves.push(node);
    }
}

/// Non-`and` constraint node → single display row (no indent/number).
fn constraint_row_inner(constraint: &Value) -> SpecLine {
    let line = constraint_summary(constraint);
    match line {
        SpecLine::Warn(text) => SpecLine::Warn(text.trim_start().to_owned()),
        SpecLine::Body(text) => SpecLine::Body(text.trim_start().to_owned()),
        other => other,
    }
}

/// `lo ≤ var ≤ hi` style row for one bound group. Strict bounds keep
/// their strictness on the matching side only.
fn bound_group_row(group: &BoundGroup) -> SpecLine {
    let var = &group.var;
    let rel = |strict: bool| if strict { "<" } else { "<=" };
    let text = match (&group.lower, &group.upper) {
        (Some((lo, ls)), Some((hi, hs))) => {
            format!("{lo} {} {var} {} {hi}", rel(*ls), rel(*hs))
        }
        (Some((lo, ls)), None) => format!("{lo} {} {var}", rel(*ls)),
        (None, Some((hi, hs))) => format!("{var} {} {hi}", rel(*hs)),
        (None, None) => var.clone(),
    };
    SpecLine::Body(text)
}

/// Ordering slot inside one flattened `and` group: either a merged
/// bound row or a leaf that kept its own summary line.
enum ConstraintSlot {
    Group(usize),
    Line(SpecLine),
}

/// All display rows for the spec `constraints` array: `and`
/// conjunctions flatten into per-variable bound rows (`1 ≤ A ≤ 100`),
/// every other node keeps its one-line summary. Order follows the
/// first appearance of each group/leaf.
pub(crate) fn constraint_rows(constraints: &[Value]) -> Vec<SpecLine> {
    let mut rows = Vec::new();
    for constraint in constraints {
        if constraint["kind"].as_str() == Some("and") {
            let mut leaves = Vec::new();
            flatten_and(constraint, &mut leaves);
            let mut groups: Vec<BoundGroup> = Vec::new();
            let mut seq: Vec<ConstraintSlot> = Vec::new();
            for leaf in leaves {
                match compare_bound(leaf) {
                    Some((var, side, value, strict)) => {
                        let gi = if let Some(i) = groups.iter().position(|g| g.var == var) {
                            i
                        } else {
                            groups.push(BoundGroup {
                                var,
                                ..BoundGroup::default()
                            });
                            seq.push(ConstraintSlot::Group(groups.len() - 1));
                            groups.len() - 1
                        };
                        let group = &mut groups[gi];
                        let slot = match side {
                            BoundSide::Lower => &mut group.lower,
                            BoundSide::Upper => &mut group.upper,
                        };
                        if slot.is_none() {
                            *slot = Some((value, strict));
                        } else {
                            group.extra.push(constraint_row_inner(leaf));
                        }
                    }
                    None => seq.push(ConstraintSlot::Line(constraint_row_inner(leaf))),
                }
            }
            for slot in seq {
                match slot {
                    ConstraintSlot::Group(i) => {
                        rows.push(bound_group_row(&groups[i]));
                        rows.extend(std::mem::take(&mut groups[i].extra));
                    }
                    ConstraintSlot::Line(line) => rows.push(line),
                }
            }
        } else {
            rows.push(constraint_row_inner(constraint));
        }
    }
    rows
}

/// `N. ` numbered form of a constraint row, preserving warning style.
pub(crate) fn numbered_constraint_row(line: &SpecLine, index: usize) -> SpecLine {
    let prefix = format!("  {}. ", index + 1);
    match line {
        SpecLine::Warn(text) => SpecLine::Warn(format!("{prefix}{text}")),
        SpecLine::Body(text) => SpecLine::Body(format!("{prefix}{text}")),
        SpecLine::Meta(text) => SpecLine::Meta(format!("{prefix}{text}")),
        SpecLine::Section(text) => SpecLine::Section(format!("{prefix}{text}")),
        SpecLine::Code(text) => SpecLine::Code(format!("{prefix}{text}")),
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

    if spec["input"].is_object() {
        lines.push(SpecLine::Body(String::new()));
        lines.push(SpecLine::Section("== input schema ==".to_string()));
        lines.extend(schema_lines(&spec["input"], 1));
    }

    let rows = constraint_rows(array(&spec["constraints"]));
    lines.push(SpecLine::Body(String::new()));
    lines.push(SpecLine::Section(format!(
        "== constraints ({}) ==",
        rows.len()
    )));
    if rows.is_empty() {
        lines.push(SpecLine::Body("  (none)".to_string()));
    }
    for (index, row) in rows.iter().enumerate() {
        lines.push(numbered_constraint_row(row, index));
    }

    lines.extend(spec_evidence_lines(spec));
    lines
}

/// `spec.get` report → the Analysis digest projection (#532): the same
/// facts as [`spec_lines`] reordered by observation priority —
/// completeness, constraints, input shape, symbol types, resource
/// limits, analysis conclusions stay in their own sections — minus the
/// provenance/meta header that only matters in the Spec detail view.
/// Constraints lead because they are the values a contestant checks
/// first; `unknown` constraints and `unparsed` leftovers keep their
/// warning style so nothing interpretable is hidden.
pub(crate) fn spec_digest_lines(report: &Value) -> Vec<SpecLine> {
    let spec = &report["spec"];
    let mut lines = Vec::new();

    let unparsed = array(&spec["unparsed"]);
    if !unparsed.is_empty() {
        lines.push(SpecLine::Warn(format!(
            "spec incomplete — {} unparsed item(s)",
            unparsed.len()
        )));
    }

    let rows = constraint_rows(array(&spec["constraints"]));
    lines.push(SpecLine::Section(format!(
        "== constraints ({}) ==",
        rows.len()
    )));
    if rows.is_empty() {
        lines.push(SpecLine::Body("  (none)".to_string()));
    }
    for (index, row) in rows.iter().enumerate() {
        lines.push(numbered_constraint_row(row, index));
    }

    // No schema payload means no heading — an empty `== input ==`
    // section is worse than none (#532).
    if spec["input"].is_object() {
        lines.push(SpecLine::Section("== input ==".to_string()));
        lines.extend(schema_lines(&spec["input"], 1));
    }

    let symbols = array(&spec["symbols"]);
    if !symbols.is_empty() {
        lines.push(SpecLine::Section(format!(
            "== symbols ({}) ==",
            symbols.len()
        )));
        for symbol in symbols {
            lines.push(SpecLine::Body(format!(
                "  {} ({}) {}",
                str_of(&symbol["id"]),
                str_of(&symbol["display"]),
                symbol_type_text(&symbol["ty"])
            )));
        }
    }

    let limits = &spec["limits"];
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

    if !unparsed.is_empty() {
        lines.push(SpecLine::Section(format!(
            "== unparsed ({}) ==",
            unparsed.len()
        )));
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
    }
    for note in array(&spec["notes"]).iter().filter_map(Value::as_str) {
        lines.push(SpecLine::Warn(format!("note: {note}")));
    }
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

    // ------------------------------------------------------------------
    // #532 Tests-section priority lines
    // ------------------------------------------------------------------

    fn test_report(summary: &Value, cases: &Value) -> Value {
        json!({
            "problem": "abc351_a",
            "profile": {"id": "ac-local/default"},
            "limits": {"time_limit_ms": 2000, "memory_limit_bytes": 1_073_741_824},
            "build": {"ok": true, "wall_time_ms": 812},
            "summary": summary,
            "cases": cases
        })
    }

    #[test]
    fn test_summary_line_keeps_pass_exec_fail_distinct() {
        let report = test_report(
            &json!({"total": 5, "case_pass": 3, "execution_pass": 1,
                   "case_fail": 1, "error": 0,
                   "max_wall_time_ms": 42, "max_peak_rss_bytes": 1_048_576}),
            &json!([]),
        );
        let (line, outcome) = test_summary_line(&report, 200).unwrap();
        assert_eq!(outcome, TestOutcome::Fail);
        assert!(line.contains("5 cases"), "{line}");
        assert!(line.contains("3 pass"), "{line}");
        assert!(line.contains("1 exec"), "{line}");
        assert!(line.contains("1 fail"), "{line}");
        assert!(line.contains("max 42ms"), "{line}");
        assert!(line.contains("1.0MiB") || line.contains("1.0"), "{line}");
    }

    #[test]
    fn test_summary_line_exec_only_is_not_a_pass() {
        let report = test_report(
            &json!({"total": 2, "case_pass": 0, "execution_pass": 2,
                   "case_fail": 0, "error": 0,
                   "max_wall_time_ms": 1, "max_peak_rss_bytes": 0}),
            &json!([]),
        );
        let (_, outcome) = test_summary_line(&report, 200).unwrap();
        assert_eq!(outcome, TestOutcome::ExecOnly);
    }

    #[test]
    fn test_summary_line_all_pass_and_width_fallbacks() {
        let report = test_report(
            &json!({"total": 3, "case_pass": 3, "execution_pass": 0,
                   "case_fail": 0, "error": 0,
                   "max_wall_time_ms": 7, "max_peak_rss_bytes": 0}),
            &json!([]),
        );
        let (line, outcome) = test_summary_line(&report, 200).unwrap();
        assert_eq!(outcome, TestOutcome::Pass);
        assert!(line.contains("3 pass"), "{line}");
        // Narrow widths degrade to the compact p/e/f/x form, never
        // tail-truncating the measured max values.
        let (compact, _) = test_summary_line(&report, 30).unwrap();
        assert!(compact.contains("3p"), "{compact}");
        assert!(unicode_width::UnicodeWidthStr::width(compact.as_str()) <= 30);
    }

    #[test]
    fn test_summary_line_skips_build_failure_and_zero_cases() {
        let mut report = test_report(&json!({"total": 0}), &json!([]));
        assert!(test_summary_line(&report, 200).is_none());
        report["build"]["ok"] = json!(false);
        report["summary"] = json!({"total": 3});
        assert!(test_summary_line(&report, 200).is_none());
    }

    #[test]
    fn test_failure_line_names_failing_cases() {
        let report = test_report(
            &json!({"total": 3, "case_pass": 1, "execution_pass": 0,
                   "case_fail": 1, "error": 1}),
            &json!([
                {"name": "case-01", "verdict": "CasePass"},
                {"name": "case-07", "verdict": "CaseFail",
                 "comparison": {"matched": false, "first_diff": {"line": 3}}},
                {"name": "case-09", "verdict": "Error", "failure": "TimeLimit"}
            ]),
        );
        let line = test_failure_line(&report).unwrap();
        assert_eq!(line, "fails case-07 WA(dL3) · case-09 TLE");
    }

    #[test]
    fn test_failure_line_none_when_all_pass() {
        let report = test_report(
            &json!({"total": 1, "case_pass": 1}),
            &json!([{"name": "case-01", "verdict": "CasePass"}]),
        );
        assert!(test_failure_line(&report).is_none());
    }

    #[test]
    fn test_meta_line_demotes_build_profile() {
        let report = test_report(&json!({}), &json!([]));
        let line = test_meta_line(&report);
        assert!(line.contains("ac-local/default"), "{line}");
        assert!(line.contains("lim 2000ms"), "{line}");
        assert!(line.contains("build ok 812ms"), "{line}");
    }

    // ------------------------------------------------------------------
    // #532 Analysis digest ordering
    // ------------------------------------------------------------------

    #[test]
    fn spec_digest_lines_prioritizes_constraints_and_keeps_warnings() {
        let lines = spec_digest_lines(&spec_report());
        let texts: Vec<&str> = lines.iter().map(SpecLine::text).collect();
        let pos = |needle: &str| {
            texts
                .iter()
                .position(|t| t.contains(needle))
                .unwrap_or_else(|| panic!("missing {needle} in {texts:?}"))
        };
        // Observation priority: unparsed warning leads, constraints
        // precede input shape, symbols and limits; leftovers trail.
        assert!(pos("spec incomplete") < pos("== constraints"));
        assert!(pos("== constraints") < pos("== input =="));
        assert!(pos("== input ==") < pos("== symbols"));
        assert!(pos("== symbols") < pos("== limits =="));
        assert!(pos("== limits ==") < pos("== unparsed"));
        // The `unknown` constraint keeps its warning styling.
        assert!(
            lines
                .iter()
                .any(|l| matches!(l, SpecLine::Warn(t) if t.contains("unknown: odd phrasing")))
        );
        // Provenance metadata stays in the Spec detail view only.
        assert!(!texts.iter().any(|t| t.contains("content_hash")));
    }

    #[test]
    fn humanize_var_name_strips_legacy_typed_markers() {
        assert_eq!(humanize_var_name("A_var:i"), "A_i");
        assert_eq!(humanize_var_name("A_int:1"), "A_1");
        assert_eq!(humanize_var_name("A_{var:i,var:j}"), "A_{i,j}");
        assert_eq!(humanize_var_name("N"), "N");
        assert_eq!(humanize_var_name("x:y"), "x:y");
    }

    #[test]
    fn bound_rows_humanize_legacy_index_names() {
        let rows = constraint_rows(&[json!({
            "kind": "and",
            "items": [
                {"kind": "compare", "lhs": "1", "op": "le", "rhs": "var:A_var:i"},
                {"kind": "compare", "lhs": "var:A_var:i", "op": "le", "rhs": "100"}
            ]
        })]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text(), "1 <= A_i <= 100");
    }

    #[test]
    fn global_predicate_omits_empty_args() {
        let zero = constraint_summary(&json!({
            "kind": "global_predicate",
            "predicate": {"kind": "all_inputs_integer"},
            "target": "-",
            "args": []
        }));
        assert_eq!(zero.text().trim_start(), "all_inputs_integer");
        let two = constraint_summary(&json!({
            "kind": "global_predicate",
            "predicate": {"kind": "range_check"},
            "target": "-",
            "args": ["a", "b"]
        }));
        assert_eq!(two.text().trim_start(), "range_check args=2");
    }

    #[test]
    fn spec_digest_skips_input_heading_without_schema() {
        let mut report = spec_report();
        report["spec"]["input"] = Value::Null;
        let texts: Vec<String> = spec_digest_lines(&report)
            .iter()
            .map(|l| l.text().to_owned())
            .collect();
        assert!(!texts.iter().any(|t| t.contains("== input ==")));
    }
}
