//! Rendering and read-only inspection of local test cases.

use std::fs;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::commands::emit;
use crate::error::{Result, io};
use crate::ui::{Spinner, Style, Ui};
use crate::workspace::ProblemRef;

use super::cases::CollectedCases;
use super::engine::{Verdict, diff};
use super::run::CaseTiming;
use super::{SkippedTarget, TestReport};

/// One evaluated case, with the I/O captured for that execution.
#[derive(Debug)]
pub(crate) struct CaseReport {
    pub problem: ProblemRef,
    pub case: usize,
    pub verdict: Verdict,
    pub pass: bool,
    pub status: &'static str,
    pub exit_code: Option<i32>,
    pub elapsed_ms: u64,
    pub timing_us: Option<CaseTiming>,
    pub input_file: String,
    pub input_digest: Option<ring::digest::Digest>,
    pub input: Option<String>,
    pub expected: String,
    pub actual: String,
    pub stderr: String,
    pub cmd: String,
}

pub(super) fn filename(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

pub(super) fn rerun(problem: &ProblemRef, case: usize) -> String {
    format!("atc test {} --case {case}", problem.key())
}

pub(super) fn render(ui: Ui, report: &TestReport, detail: bool, timeout: Duration, json: bool) {
    if json {
        let cases: Vec<_> = report
            .cases
            .iter()
            .map(|c| case_json(c, detail, timeout))
            .collect();
        emit(
            true,
            &json!({
                "pass": report.all_pass,
                "timing": report.timing,
                "dependencies": report.dependencies,
                "skipped": skipped_json(&report.skipped),
                "cases": cases,
            }),
            || {},
        );
        return;
    }
    for c in report.cases.iter().filter(|c| detail || !c.pass) {
        print_detail(ui, c, timeout);
    }
    let hidden_stderr = report
        .cases
        .iter()
        .filter(|c| c.pass && !detail && !c.stderr.is_empty())
        .count();
    if hidden_stderr > 0 {
        println!(
            "{hidden_stderr} passing case(s) wrote stderr. Use --case N or --verbose to see it."
        );
    }
    print_skips(ui, &report.skipped);
    let passed = report.cases.iter().filter(|c| c.pass).count();
    println!("{passed} passed, {} failed", report.cases.len() - passed);
    println!("{}", ui.dim(&report.timing.to_string()));
}

pub(super) fn print_rows(ui: Ui, cases: &[CaseReport], spinner: &Spinner) {
    for c in cases {
        let mark = if c.pass {
            ui.ok(c.verdict.label())
        } else {
            ui.err(c.verdict.label())
        };
        let elapsed = if c.verdict == Verdict::Ce {
            "unrun".to_owned()
        } else {
            format!("{}ms", c.elapsed_ms)
        };
        spinner.print_result(&format!(
            "{mark} {}  case {} ({})  {elapsed}",
            c.problem.display(),
            c.case,
            safe_line(&c.input_file)
        ));
    }
}

fn case_json(c: &CaseReport, detail: bool, timeout: Duration) -> Value {
    let reason = reason(c, timeout);
    let mut row = json!({
        "contest": c.problem.contest(),
        "task": c.problem.task(),
        "label": c.problem.label,
        "case": c.case,
        "input_file": c.input_file,
        "status": c.status,
        "verdict": c.verdict.label(),
        "pass": c.pass,
        "elapsed_ms": c.elapsed_ms,
        "timing_us": c.timing_us,
        "exit_code": c.exit_code,
        "cmd": c.cmd,
        "has_stderr": !c.stderr.is_empty(),
        "reason": reason,
    });
    if detail || !c.pass {
        row["input"] = json!(c.input);
        row["expected"] = json!(c.expected);
        row["actual"] = if c.verdict == Verdict::Ce {
            Value::Null
        } else {
            json!(c.actual)
        };
        row["stderr"] = json!(c.stderr);
    }
    row
}

fn reason(c: &CaseReport, timeout: Duration) -> Option<String> {
    match c.verdict {
        Verdict::Pass => None,
        Verdict::Wa => Some("output differs from expected".to_owned()),
        Verdict::Re => Some(c.exit_code.map_or_else(
            || "process ended without an exit code".to_owned(),
            |code| format!("process exited with code {code}"),
        )),
        Verdict::Tle => Some(format!("exceeded the {}s timeout", timeout.as_secs_f64())),
        Verdict::Ce => Some("build failed before the case ran".to_owned()),
    }
}

fn print_detail(ui: Ui, c: &CaseReport, timeout: Duration) {
    println!(
        "\n{}",
        ui.paint(
            &format!(
                "{} case {} ({})",
                c.problem.display(),
                c.case,
                safe_line(&c.input_file)
            ),
            Style::Bold
        ),
    );
    if let Some(reason) = reason(c, timeout) {
        println!("  {}: {reason}", c.verdict.label());
    }
    if c.verdict == Verdict::Ce {
        print_value("build diagnostic", &c.stderr, 50, 240);
        println!("  stdout: (unrun)");
    } else {
        print_value("input", c.input.as_deref().unwrap_or_default(), 20, 180);
        print_value("expected", &c.expected, 20, 180);
        print_value("stdout", &c.actual, 20, 180);
        if !c.stderr.is_empty() {
            print_value("stderr", &c.stderr, 20, 180);
        }
        if c.verdict == Verdict::Wa
            && (c.expected.lines().count() > 1 || c.actual.lines().count() > 1)
        {
            println!("  diff (- expected, + stdout)");
            for line in diff(&c.expected, &c.actual) {
                let line_text = format!("{}{}", line.marker, preview_line(&line.text, 180));
                let line_text = if line.marker == ' ' {
                    ui.dim(&line_text)
                } else {
                    ui.err(&line_text)
                };
                println!("    {line_text}");
            }
        }
    }
    println!("  rerun: {}", c.cmd);
    println!("  full output: {} --json", c.cmd);
}

pub(super) fn list(
    sets: &CollectedCases,
    skipped: &[SkippedTarget],
    case: Option<usize>,
    json: bool,
) -> Result<()> {
    let mut listed = Vec::new();
    for (problem, pairs) in sets {
        for (index, (input, expected)) in pairs.iter().enumerate() {
            let input_file = filename(input);
            let input = fs::read(input).map_err(|e| io(input, e))?;
            let input = String::from_utf8_lossy(&input);
            let expected = fs::read_to_string(expected).map_err(|e| io(expected, e))?;
            let case = case.unwrap_or(index + 1);
            let cmd = rerun(problem, case);
            if json {
                listed.push(json!({
                    "contest": problem.contest(), "task": problem.task(), "label": problem.label,
                    "case": case, "input_file": input_file, "input": input, "expected": expected, "cmd": cmd,
                }));
            } else {
                println!(
                    "{} case {case} ({})",
                    problem.display(),
                    safe_line(&input_file)
                );
                print_value("input", &input, 20, 180);
                print_value("expected", &expected, 20, 180);
                println!("  run: {cmd}");
                println!("  full input and expected output: {cmd} --list --json");
            }
        }
    }
    emit(
        json,
        &json!({"cases": listed, "skipped": skipped_json(skipped)}),
        || {
            print_skips(Ui::detect(false), skipped);
        },
    );
    Ok(())
}

fn print_value(label: &str, text: &str, max_lines: usize, max_chars: usize) {
    if text.is_empty() {
        println!("  {label}: (empty)");
    } else if text.lines().count() == 1 {
        println!(
            "  {label}: {}",
            preview_line(text.lines().next().unwrap_or_default(), max_chars)
        );
    } else {
        println!("  {label}:");
        for line in preview_lines(text, max_lines, max_chars) {
            println!("    {line}");
        }
    }
}

fn skipped_json(skipped: &[SkippedTarget]) -> Vec<Value> {
    skipped
        .iter()
        .map(|s| {
            json!({
                "contest": s.problem.contest(),
                "task": s.problem.task(),
                "label": s.problem.label,
                "reason": s.reason,
            })
        })
        .collect()
}

fn print_skips(ui: Ui, skipped: &[SkippedTarget]) {
    for s in skipped {
        println!(
            "{}",
            ui.dim(&format!(
                "skipped {}: {}",
                s.problem.display(),
                safe_line(&s.reason)
            ))
        );
    }
}

pub(crate) fn safe_line(line: &str) -> String {
    let mut text = String::with_capacity(line.len());
    for c in line.chars() {
        if c.is_control() {
            text.extend(c.escape_default());
        } else {
            text.push(c);
        }
    }
    text
}

/// Keeps the first compiler diagnostics (including source positions).
/// Cargo may render diagnostics to stderr instead of JSON.
pub(super) fn cargo_diagnostic(stdout: &[u8], stderr: &[u8]) -> String {
    let mut rendered = stdout
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter(|value| value["message"]["level"] == "error")
        .filter_map(|value| value["message"]["rendered"].as_str().map(str::to_owned))
        .take(3)
        .collect::<String>();
    if rendered.is_empty() {
        let stderr = String::from_utf8_lossy(stderr);
        let lines: Vec<_> = stderr.lines().collect();
        let start = lines
            .iter()
            .position(|line| line.starts_with("error"))
            .unwrap_or(0);
        rendered = lines[start..].join("\n");
    }
    preview_lines(&rendered, 50, 240).join("\n")
}

pub(crate) fn preview_line(line: &str, max_chars: usize) -> String {
    let mut chars = line.chars();
    let mut text = safe_line(&chars.by_ref().take(max_chars).collect::<String>());
    if chars.next().is_some() {
        text.push_str("… (line truncated)");
    }
    text
}

pub(crate) fn preview_lines(text: &str, max_lines: usize, max_chars: usize) -> Vec<String> {
    let mut lines = text.lines();
    let mut rows: Vec<_> = lines
        .by_ref()
        .take(max_lines)
        .map(|line| preview_line(line, max_chars))
        .collect();
    if lines.next().is_some() {
        rows.push("… (more lines)".to_owned());
    }
    rows
}
