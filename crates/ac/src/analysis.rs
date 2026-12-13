//! Static resource analysis adapter (issue #157; ADR-0008/0009/0010).
//!
//! Thin orchestration over the four analysis cores — `ac-spec`
//! (statement HTML → `ac-spec/1` Problem Spec), `ac-max` (handwritten
//! cost expression → `BoundResult`), `ac-iogen` (I/O skeletons and the
//! edit-boundary judge), and `ac-analysis` (the guarantee contract the
//! `BoundResult` carries). The cores stay OJ/CLI/DB-independent (R9);
//! every persisted artifact lives under `<problem>/analysis/` in the
//! session workspace.
//!
//! Layout (see `docs/workspace-layout.md`):
//!
//! - `analysis/statement.html` — the raw statement body the spec was
//!   extracted from; the typed [`ProblemSpec`] is re-derived from it on
//!   every read (the `ac-spec/1` AST cannot round-trip through
//!   `serde_json` — its recursive internally-tagged enums overflow the
//!   trait solver, so HTML is the persisted source of truth).
//! - `analysis/spec.json` — JSON projection of the spec for humans and
//!   tools (expressions render as canonical `Expr::key` strings).
//! - `analysis/spec.meta.json` — fetch/extraction provenance sidecar.
//! - `analysis/bounds/<name>.json` — [`MaxSolveReport`] per solve.
//! - `analysis/io/<style>.rs` — generated skeletons (`--write` only).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ac_analysis::BoundResult;
use ac_spec::{Constraint, Expr, FactProvenance, ProblemSpec, Schema, SymbolType};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest as _;

use crate::contest::StatementHtml;

/// Directory under a problem workspace holding analysis artifacts.
pub const ANALYSIS_DIR: &str = "analysis";
/// JSON projection of the spec (`analysis/spec.json`). Expressions
/// render as canonical [`Expr::key`] strings — the `ac-spec/1` AST is
/// not JSON-serializable, so this view is read-only.
const SPEC_FILE: &str = "spec.json";
/// Raw statement HTML the spec is re-derived from.
const STATEMENT_FILE: &str = "statement.html";
/// Spec provenance sidecar file name.
const SPEC_META_FILE: &str = "spec.meta.json";
/// Directory for `max.solve` results.
const BOUNDS_DIR: &str = "bounds";
/// Directory for `io.generate --write` skeletons.
const IO_DIR: &str = "io";
/// Default `max.solve` result name.
const DEFAULT_BOUND_NAME: &str = "default";

/// Provenance sidecar (`analysis/spec.meta.json`), mirroring the
/// `testcases/samples/.meta.json` pattern.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpecMeta {
    /// Canonical statement URL the spec was extracted from.
    pub source: String,
    /// Fetch time, unix milliseconds (original fetch on cache hits).
    pub fetched_at: i64,
    /// SHA-256 of the raw statement body, hex.
    pub content_hash: String,
    /// Statement language the spec was extracted from.
    pub lang: String,
    /// Official task screen name.
    pub task: String,
}

/// `spec.build` wire report.
#[derive(Clone, Debug, Serialize)]
pub struct SpecBuildReport {
    /// Session id; `None` for sessionless work units (#504).
    pub session: Option<ac_session::session::SessionId>,
    /// Workspace directory name of the problem.
    pub problem: String,
    /// Official task screen name.
    pub task: String,
    /// Statement language the spec was extracted from.
    pub lang: String,
    /// Whether every statement line was interpreted.
    pub complete: bool,
    /// Number of uninterpreted lines (`spec.unparsed`).
    pub unparsed: usize,
    /// Number of declared input symbols.
    pub symbols: usize,
    /// Number of extracted constraints.
    pub constraints: usize,
    /// `ac-spec` validation diagnostics (severity + message).
    pub diagnostics: Vec<String>,
    /// Manual source identity and references, when `spec.toml` exists.
    pub manual: Option<ManualSpecReport>,
    /// Detectable official/manual contradictions.
    pub conflicts: Vec<String>,
    /// Manual source parse or resolution error; official extraction remains saved.
    pub manual_error: Option<String>,
    /// Persisted spec path.
    pub spec_path: PathBuf,
    /// Persisted provenance sidecar path.
    pub meta_path: PathBuf,
    /// Whether the statement body came from the shared cache.
    pub from_cache: bool,
    /// Whether a stale cache entry was served.
    pub stale: bool,
}

/// `spec.get` wire report: the persisted spec plus its provenance.
#[derive(Clone, Debug, Serialize)]
pub struct SpecGetReport {
    /// Session id; `None` for sessionless work units (#504).
    pub session: Option<ac_session::session::SessionId>,
    /// Workspace directory name of the problem.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Persisted official projection path, when that projection exists.
    /// Manual-only specs report their source through `manual.source_file`.
    pub spec_path: Option<PathBuf>,
    /// Persisted official provenance sidecar path, when it exists.
    pub meta_path: Option<PathBuf>,
    /// The `ac-spec/1` document as a JSON projection (see
    /// [`spec_json`]); the typed AST itself is not JSON-serializable.
    pub spec: Value,
    /// Official extraction retained as a separate fact set when available.
    pub official_spec: Option<Value>,
    /// Manual source identity and references, when `spec.toml` exists.
    pub manual: Option<ManualSpecReport>,
    /// Detectable official/manual contradictions; the manual value remains
    /// effective and both sources remain visible.
    pub conflicts: Vec<String>,
    /// Fetch/extraction provenance, when the sidecar exists.
    pub meta: Option<SpecMeta>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ManualSpecReport {
    pub source_file: PathBuf,
    pub sha256: String,
    pub unsupported: usize,
    pub samples: Vec<crate::spec_manual::SampleReference>,
}

fn manual_spec_report(manual: &crate::spec_manual::ManualSpec) -> ManualSpecReport {
    ManualSpecReport {
        source_file: manual.source_file.clone(),
        sha256: manual.sha256.clone(),
        unsupported: manual
            .spec
            .unparsed
            .iter()
            .filter(|item| item.stage == ac_spec::UnparsedStage::Manual)
            .count(),
        samples: manual.samples.clone(),
    }
}

/// `max.solve` wire report; also the persisted `bounds/<name>.json`
/// shape.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MaxSolveReport {
    /// Session id; `None` for sessionless work units (#504).
    pub session: Option<ac_session::session::SessionId>,
    /// Workspace directory name of the problem.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Result name under `analysis/bounds/`.
    pub name: String,
    /// Cost expression as submitted.
    pub cost: String,
    /// Canonical `BoundResult` (guarantee axes included).
    pub result: BoundResult,
    /// Solver layer/method that produced the bound.
    pub method: String,
    /// Solver detail notes (fallbacks, budgets, dropped constraints).
    pub detail: String,
    /// Whether the reported bounds are exact integers.
    pub exact: bool,
    /// Feasible witness behind the lower bound, when found.
    pub witness: Option<BTreeMap<String, String>>,
    /// Persisted result path.
    pub path: PathBuf,
}

/// `io.generate` wire report.
#[derive(Clone, Debug, Serialize)]
pub struct IoGenerateReport {
    /// Session id; `None` for sessionless work units (#504).
    pub session: Option<ac_session::session::SessionId>,
    /// Workspace directory name of the problem.
    pub problem: String,
    /// Official task screen name, when known.
    pub task: Option<String>,
    /// Reader style used (`token`, `scanner`, `line`, `proconio`).
    pub style: String,
    /// Whether the style builds with the standard library alone.
    pub std_only: bool,
    /// Complete generated `.rs` source (the preview payload).
    pub source: String,
    /// Persisted skeleton path; `None` for preview-only calls.
    pub path: Option<PathBuf>,
    /// Whether the skeleton was written under `analysis/io/`.
    pub written: bool,
}

/// `io.judge` wire report. A refused plan is a normal result, not an
/// IPC error — the rejection reason is data.
#[derive(Clone, Debug, Serialize)]
pub struct IoJudgeReport {
    /// Whether the plan passed every precondition.
    pub accepted: bool,
    /// Rejection reason when `accepted` is `false`.
    pub rejection: Option<String>,
}

/// `<problem>/analysis` directory.
#[must_use]
pub fn analysis_dir(problem_dir: &Path) -> PathBuf {
    problem_dir.join(ANALYSIS_DIR)
}

pub(crate) fn spec_path(problem_dir: &Path) -> PathBuf {
    analysis_dir(problem_dir).join(SPEC_FILE)
}

fn statement_path(problem_dir: &Path) -> PathBuf {
    analysis_dir(problem_dir).join(STATEMENT_FILE)
}

fn spec_meta_path(problem_dir: &Path) -> PathBuf {
    analysis_dir(problem_dir).join(SPEC_META_FILE)
}

/// Re-derives the persisted [`ProblemSpec`] from the stored statement
/// HTML and provenance sidecar.
///
/// # Errors
///
/// A description when `analysis/statement.html` or
/// `analysis/spec.meta.json` is missing or the HTML cannot be decoded;
/// the message points at `spec.build` for the missing case.
pub fn load_spec(problem_dir: &Path) -> Result<ProblemSpec, String> {
    let official = load_official_spec(problem_dir).ok();
    crate::spec_manual::resolve(problem_dir, official).map(|resolved| resolved.effective)
}

pub(crate) fn load_official_spec(problem_dir: &Path) -> Result<ProblemSpec, String> {
    let html_path = statement_path(problem_dir);
    let html = std::fs::read(&html_path).map_err(|err| {
        if html_path.exists() {
            format!("cannot read {}: {err}", html_path.display())
        } else {
            format!(
                "no persisted spec at {}; run `ac analyze spec build` first",
                spec_path(problem_dir).display()
            )
        }
    })?;
    let html = String::from_utf8(html)
        .map_err(|err| format!("cannot decode {} as UTF-8: {err}", html_path.display()))?;
    let meta = load_spec_meta(problem_dir).ok_or_else(|| {
        format!(
            "missing provenance sidecar {}; rerun `ac analyze spec build`",
            spec_meta_path(problem_dir).display()
        )
    })?;
    let (spec, _) = spec_from_html(
        &meta.task,
        &html,
        &meta.fetched_at.to_string(),
        Some(&meta.lang),
    );
    Ok(spec)
}

/// Loads the spec provenance sidecar; `None` when absent or malformed
/// (provenance loss never blocks reads of the spec itself).
#[must_use]
pub fn load_spec_meta(problem_dir: &Path) -> Option<SpecMeta> {
    let text = std::fs::read_to_string(spec_meta_path(problem_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Runs the `ac-spec` pipeline on raw task-page HTML: structural parse
/// → language selection → extraction → validation diagnostics.
///
/// `problem` is the task screen name recorded in the spec's
/// [`VersionedRef`](ac_analysis::VersionedRef) source id; `fetched` is
/// the statement version string (fetch time on the wire).
#[must_use]
pub fn spec_from_html(
    problem: &str,
    html: &str,
    fetched: &str,
    lang: Option<&str>,
) -> (ProblemSpec, Vec<String>) {
    let (doc, limits) = ac_spec::parse_task_html(problem, html, fetched);
    let spec = ac_spec::extract_spec(&doc, lang.unwrap_or("ja"), &limits);
    let diagnostics = ac_spec::validate_spec(&spec)
        .iter()
        .map(|d| format!("{:?}: {}", d.severity, d.message))
        .collect();
    (spec, diagnostics)
}

/// Extracts and persists the spec for one fetched statement.
///
/// # Errors
///
/// [`std::io::Error`] description on filesystem failure.
pub fn build_spec(
    session: Option<&ac_session::session::SessionId>,
    problem: &str,
    task: &str,
    html: &StatementHtml,
    lang: Option<&str>,
    problem_dir: &Path,
) -> Result<SpecBuildReport, String> {
    let body = String::from_utf8_lossy(&html.body);
    let fetched = html.fetched_at.to_string();
    let (spec, mut diagnostics) = spec_from_html(task, &body, &fetched, lang);
    let meta = SpecMeta {
        source: html.url.clone(),
        fetched_at: html.fetched_at,
        content_hash: format!("{:x}", sha2::Sha256::digest(&html.body)),
        lang: spec.language.clone(),
        task: task.to_owned(),
    };
    persist_spec(problem_dir, &spec, &meta, &html.body)?;
    let (manual, conflicts, manual_error) =
        match crate::spec_manual::resolve(problem_dir, Some(spec.clone())) {
            Ok(resolved) => (
                resolved.manual.as_ref().map(manual_spec_report),
                resolved.conflicts,
                None,
            ),
            Err(err) => {
                diagnostics.push(format!("manual spec: {err}"));
                (None, Vec::new(), Some(err))
            }
        };
    Ok(SpecBuildReport {
        session: session.cloned(),
        problem: problem.to_owned(),
        task: task.to_owned(),
        lang: spec.language.clone(),
        complete: spec.is_complete(),
        unparsed: spec.unparsed.len(),
        symbols: spec.symbols.len(),
        constraints: spec.constraints.len(),
        diagnostics,
        manual,
        conflicts,
        manual_error,
        spec_path: spec_path(problem_dir),
        meta_path: spec_meta_path(problem_dir),
        from_cache: html.from_cache,
        stale: html.stale,
    })
}

/// Writes `statement.html` + `spec.json` + `spec.meta.json` under
/// `analysis/`. The HTML is the persisted source of truth; `spec.json`
/// is a derived JSON projection.
///
/// # Errors
///
/// [`std::io::Error`] description on filesystem failure.
pub fn persist_spec(
    problem_dir: &Path,
    spec: &ProblemSpec,
    meta: &SpecMeta,
    html_body: &[u8],
) -> Result<(), String> {
    let dir = analysis_dir(problem_dir);
    std::fs::create_dir_all(&dir)
        .map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
    std::fs::write(statement_path(problem_dir), html_body).map_err(|err| {
        format!(
            "cannot write {}: {err}",
            statement_path(problem_dir).display()
        )
    })?;
    let projection = serde_json::to_string_pretty(&spec_json(spec))
        .map_err(|err| format!("cannot encode spec projection: {err}"))?;
    std::fs::write(spec_path(problem_dir), format!("{projection}\n"))
        .map_err(|err| format!("cannot write {}: {err}", spec_path(problem_dir).display()))?;
    let meta_json = serde_json::to_string_pretty(meta)
        .map_err(|err| format!("cannot encode spec meta: {err}"))?;
    std::fs::write(spec_meta_path(problem_dir), format!("{meta_json}\n")).map_err(|err| {
        format!(
            "cannot write {}: {err}",
            spec_meta_path(problem_dir).display()
        )
    })?;
    Ok(())
}

/// `spec.get`: loads the persisted spec and its sidecar.
///
/// # Errors
///
/// Propagates [`load_spec`] failures.
pub fn get_spec(
    session: Option<&ac_session::session::SessionId>,
    problem: &str,
    task: Option<&str>,
    problem_dir: &Path,
) -> Result<SpecGetReport, String> {
    let official = load_official_spec(problem_dir).ok();
    let resolved = crate::spec_manual::resolve(problem_dir, official)?;
    Ok(SpecGetReport {
        session: session.cloned(),
        problem: problem.to_owned(),
        task: task.map(str::to_owned),
        spec_path: spec_path(problem_dir)
            .is_file()
            .then(|| spec_path(problem_dir)),
        meta_path: spec_meta_path(problem_dir)
            .is_file()
            .then(|| spec_meta_path(problem_dir)),
        spec: spec_json(&resolved.effective),
        official_spec: resolved.official.as_ref().map(spec_json),
        manual: resolved.manual.as_ref().map(manual_spec_report),
        conflicts: resolved.conflicts,
        meta: load_spec_meta(problem_dir),
    })
}

/// Sanitizes a user-supplied result name into a safe file stem.
fn bound_name(name: Option<&str>) -> Result<String, String> {
    let name = name.map(str::trim).filter(|n| !n.is_empty());
    let Some(name) = name else {
        return Ok(DEFAULT_BOUND_NAME.to_owned());
    };
    if name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        Ok(name.to_owned())
    } else {
        Err(format!(
            "invalid result name `{name}`; use ASCII letters, digits, `-`, `_`"
        ))
    }
}

/// `max.solve`: lowers the persisted spec plus the handwritten cost
/// expression and runs `ac-max`'s three layers. Solver failures surface
/// as a [`BoundResult`] with `Derivation::Unknown` — never a silent
/// relaxation; only cost-parse and persistence errors are `Err`.
///
/// # Errors
///
/// Descriptions for a missing/malformed spec, an unparseable cost
/// expression, an unsafe result name, or filesystem failure.
pub fn solve_max(
    session: Option<&ac_session::session::SessionId>,
    problem: &str,
    task: Option<&str>,
    problem_dir: &Path,
    cost: &str,
    name: Option<&str>,
) -> Result<MaxSolveReport, String> {
    let spec = load_spec(problem_dir)?;
    let objective =
        ac_max::cost::parse(cost).map_err(|err| format!("invalid cost expression: {err}"))?;
    let name = bound_name(name)?;
    let max_problem = ac_max::lower::lower(&spec, &objective);
    let outcome = ac_max::maximize(&max_problem);

    let dir = analysis_dir(problem_dir).join(BOUNDS_DIR);
    std::fs::create_dir_all(&dir)
        .map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
    let path = dir.join(format!("{name}.json"));
    let report = MaxSolveReport {
        session: session.cloned(),
        problem: problem.to_owned(),
        task: task.map(str::to_owned),
        name,
        cost: cost.to_owned(),
        result: outcome.result,
        method: outcome.method,
        detail: outcome.detail,
        exact: outcome.exact,
        witness: outcome.witness,
        path: path.clone(),
    };
    let json = serde_json::to_string_pretty(&report)
        .map_err(|err| format!("cannot encode result: {err}"))?;
    std::fs::write(&path, format!("{json}\n"))
        .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    Ok(report)
}

/// Parses an `io.generate` style name into [`ac_iogen::IoStyle`].
///
/// # Errors
///
/// A description listing the accepted styles.
pub fn parse_io_style(style: Option<&str>) -> Result<ac_iogen::IoStyle, String> {
    let style = style.unwrap_or("token");
    match style {
        "token" => Ok(ac_iogen::IoStyle::Token),
        "scanner" => Ok(ac_iogen::IoStyle::Scanner),
        "line" => Ok(ac_iogen::IoStyle::Line),
        "proconio" => Ok(ac_iogen::IoStyle::Proconio),
        other => Err(format!(
            "unknown io style `{other}`; expected token|scanner|line|proconio"
        )),
    }
}

/// `io.generate`: generates the skeleton for the persisted spec.
/// Preview-only unless `write` persists it under `analysis/io/` —
/// existing solutions are never touched (UC-17).
///
/// # Errors
///
/// Descriptions for a missing spec, an unsupported schema/style
/// combination ([`ac_iogen::GenerateError`]), or filesystem failure.
pub fn generate_io(
    session: Option<&ac_session::session::SessionId>,
    problem: &str,
    task: Option<&str>,
    problem_dir: &Path,
    style: ac_iogen::IoStyle,
    write: bool,
) -> Result<IoGenerateReport, String> {
    let spec = load_spec(problem_dir)?;
    let skeleton = ac_iogen::generate_io(&spec, style)
        .map_err(|err| format!("cannot generate io skeleton: {err}"))?;
    let path = if write {
        let dir = analysis_dir(problem_dir).join(IO_DIR);
        std::fs::create_dir_all(&dir)
            .map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
        let path = dir.join(format!("{}.rs", skeleton.style.name()));
        std::fs::write(&path, &skeleton.source)
            .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
        Some(path)
    } else {
        None
    };
    Ok(IoGenerateReport {
        session: session.cloned(),
        problem: problem.to_owned(),
        task: task.map(str::to_owned),
        style: skeleton.style.name().to_owned(),
        std_only: skeleton.style.is_std_only(),
        source: skeleton.source,
        path,
        written: write,
    })
}

/// `io.judge`: runs the `ac-iogen` edit-boundary judge on caller
/// supplied facts and plan (ADR-0010 D-4 — no frontend required).
///
/// # Errors
///
/// Descriptions when `facts`/`plan` are not the expected JSON shapes.
pub fn judge_edit(
    facts: &serde_json::Value,
    plan: &serde_json::Value,
) -> Result<IoJudgeReport, String> {
    let facts: ac_iogen::EditFacts = serde_json::from_value(facts.clone())
        .map_err(|err| format!("invalid edit facts: {err}"))?;
    let plan: ac_iogen::EditPlan =
        serde_json::from_value(plan.clone()).map_err(|err| format!("invalid edit plan: {err}"))?;
    match ac_iogen::judge_edit(&facts, &plan) {
        Ok(()) => Ok(IoJudgeReport {
            accepted: true,
            rejection: None,
        }),
        Err(rejection) => Ok(IoJudgeReport {
            accepted: false,
            rejection: Some(rejection.to_string()),
        }),
    }
}

/// `true` when `constraint` contains an uninterpreted
/// [`Constraint::Unknown`] node, recursing through the logical
/// combinators.
fn constraint_has_unknown(constraint: &Constraint) -> bool {
    match constraint {
        Constraint::Unknown { .. } => true,
        Constraint::And { items, .. } | Constraint::Or { items, .. } => {
            items.iter().any(constraint_has_unknown)
        }
        Constraint::Implies {
            antecedent,
            consequent,
            ..
        } => constraint_has_unknown(antecedent) || constraint_has_unknown(consequent),
        Constraint::ForAll { predicate, .. } => constraint_has_unknown(predicate),
        _ => false,
    }
}

/// `algorithm cases --from-spec` gate (#157 partial spec→`GenSpec`
/// projection): the persisted spec certifies that the statement's
/// constraint region was fully interpreted before the legacy
/// `GenSpec` text pipeline consumes it.
///
/// Supported today: completeness gating (`unparsed` empty, no
/// [`Constraint::Unknown`]). Not yet projected: schema→layout
/// declarations and typed constraint lowering — `GenSpec` still parses
/// the statement text itself.
///
/// # Errors
///
/// A description when the spec is missing, partial, or contains
/// uninterpreted constraints.
pub fn require_casegen_compatible(spec: &ProblemSpec) -> Result<(), String> {
    if !spec.is_complete() {
        return Err("persisted spec is partial (unparsed statement lines); \
             rerun without --from-spec or extend spec coverage"
            .to_owned());
    }
    if spec.constraints.iter().any(constraint_has_unknown) {
        return Err("persisted spec contains uninterpreted constraints; \
             --from-spec refuses to generate (conservative fallback)"
            .to_owned());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// spec.json projection
// ---------------------------------------------------------------------------
//
// The `ac-spec/1` AST (`Expr`/`Schema`/`Constraint`) uses recursive
// internally-tagged enums whose `Serialize` impls overflow rustc's trait
// solver when instantiated through `serde_json`. The projection below is
// a manual, read-only JSON view: every expression renders as its
// canonical [`Expr::key`] string, and leaf types that do serialize
// (provenance, spans, limits, unparsed items) go through `serde_json`
// directly. Nothing deserializes this back into a `ProblemSpec` — the
// persisted source of truth is `statement.html`.

fn prov_json(provenance: Option<&FactProvenance>) -> Value {
    provenance.map_or(Value::Null, |p| {
        serde_json::to_value(p).unwrap_or(Value::Null)
    })
}

fn expr_json(expr: &Expr) -> Value {
    Value::String(expr.key())
}

fn opt_expr_json(expr: Option<&Expr>) -> Value {
    expr.map_or(Value::Null, expr_json)
}

fn symbol_type_json(ty: &SymbolType) -> Value {
    match ty {
        SymbolType::Int => json!("int"),
        SymbolType::Unknown => json!("unknown"),
        SymbolType::String { len, alphabet } => json!({
            "kind": "string",
            "len": opt_expr_json(len.as_ref()),
            "alphabet": alphabet,
        }),
    }
}

fn symbol_json(symbol: &ac_spec::Symbol) -> Value {
    json!({
        "id": symbol.id,
        "display": symbol.display,
        "ty": symbol_type_json(&symbol.ty),
        "provenance": prov_json(symbol.provenance.as_ref()),
    })
}

fn schema_json(schema: &Schema) -> Value {
    match schema {
        Schema::Scalar {
            symbol,
            encoding,
            provenance,
        } => json!({
            "kind": "scalar",
            "symbol": symbol,
            "encoding": encoding,
            "provenance": prov_json(provenance.as_ref()),
        }),
        Schema::Record { fields, provenance } => json!({
            "kind": "record",
            "fields": fields.iter().map(schema_json).collect::<Vec<_>>(),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Schema::Repeat {
            count,
            index,
            body,
            provenance,
        } => json!({
            "kind": "repeat",
            "count": expr_json(count),
            "index": index,
            "body": schema_json(body),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Schema::Choice { arms, provenance } => json!({
            "kind": "choice",
            "arms": arms.iter().map(|arm| json!({
                "value": expr_json(&arm.value),
                "body": schema_json(&arm.body),
            })).collect::<Vec<_>>(),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Schema::Sequence { items, provenance } => json!({
            "kind": "sequence",
            "items": items.iter().map(schema_json).collect::<Vec<_>>(),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Schema::Line { body, provenance } => json!({
            "kind": "line",
            "body": schema_json(body),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Schema::UntilEof { body, provenance } => json!({
            "kind": "until_eof",
            "body": schema_json(body),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Schema::RepeatUntil {
            test_read,
            stop_condition,
            body,
            provenance,
        } => json!({
            "kind": "repeat_until",
            "test_read": schema_json(test_read),
            "stop_condition": opt_expr_json(stop_condition.as_ref()),
            "body": schema_json(body),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Schema::Unknown {
            note,
            evidence,
            provenance,
        } => json!({
            "kind": "unknown",
            "note": note,
            "evidence": serde_json::to_value(evidence).unwrap_or(Value::Null),
            "provenance": prov_json(provenance.as_ref()),
        }),
    }
}

fn predicate_kind_json(kind: &ac_spec::PredicateKind) -> Value {
    use ac_spec::PredicateKind as K;
    match kind {
        K::Tree => json!("tree"),
        K::Connected => json!("connected"),
        K::Distinct => json!("distinct"),
        K::Permutation => json!("permutation"),
        K::Sorted { order } => json!({ "kind": "sorted", "order": order }),
        K::Coprime => json!("coprime"),
        K::SimpleGraph => json!("simple_graph"),
        K::NoMultiEdges => json!("no_multi_edges"),
        K::NoSelfLoops => json!("no_self_loops"),
        K::Undirected => json!("undirected"),
        K::Directed => json!("directed"),
        K::Odd => json!("odd"),
        K::Even => json!("even"),
        K::PairwiseNe => json!("pairwise_ne"),
        K::MinDistinctValues { count } => {
            json!({ "kind": "min_distinct_values", "count": expr_json(count) })
        }
        K::UniqueSolution => json!("unique_solution"),
        K::ChoiceInput => json!("choice_input"),
        K::Custom { name } => json!({ "kind": "custom", "name": name }),
    }
}

fn constraint_json(constraint: &Constraint) -> Value {
    match constraint {
        Constraint::Compare {
            lhs,
            op,
            rhs,
            provenance,
        } => json!({
            "kind": "compare",
            "lhs": expr_json(lhs),
            "op": op,
            "rhs": expr_json(rhs),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Constraint::And { items, provenance } => json!({
            "kind": "and",
            "items": items.iter().map(constraint_json).collect::<Vec<_>>(),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Constraint::Or { items, provenance } => json!({
            "kind": "or",
            "items": items.iter().map(constraint_json).collect::<Vec<_>>(),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Constraint::Implies {
            antecedent,
            consequent,
            provenance,
        } => json!({
            "kind": "implies",
            "antecedent": constraint_json(antecedent),
            "consequent": constraint_json(consequent),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Constraint::ForAll {
            binders,
            predicate,
            provenance,
        } => json!({
            "kind": "forall",
            "binders": binders.iter().map(|b| json!({
                "var": b.var,
                "lo": expr_json(&b.lo),
                "lo_exclusive": b.lo_exclusive,
                "hi": expr_json(&b.hi),
                "hi_exclusive": b.hi_exclusive,
            })).collect::<Vec<_>>(),
            "predicate": constraint_json(predicate),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Constraint::Domain {
            symbol,
            values,
            provenance,
        } => json!({
            "kind": "domain",
            "symbol": symbol,
            "values": values.iter().map(expr_json).collect::<Vec<_>>(),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Constraint::GlobalPredicate {
            predicate,
            target,
            args,
            provenance,
        } => json!({
            "kind": "global_predicate",
            "predicate": predicate_kind_json(predicate),
            "target": target,
            "args": args.iter().map(expr_json).collect::<Vec<_>>(),
            "provenance": prov_json(provenance.as_ref()),
        }),
        Constraint::Unknown {
            note,
            evidence,
            provenance,
        } => json!({
            "kind": "unknown",
            "note": note,
            "evidence": serde_json::to_value(evidence).unwrap_or(Value::Null),
            "provenance": prov_json(provenance.as_ref()),
        }),
    }
}

/// Read-only JSON projection of a [`ProblemSpec`] for `spec.get` and
/// `analysis/spec.json`. Expressions appear as canonical `Expr::key`
/// strings; structure mirrors the `ac-spec/1` schema.
#[must_use]
pub fn spec_json(spec: &ProblemSpec) -> Value {
    json!({
        "schema_version": spec.schema_version,
        "problem": serde_json::to_value(&spec.problem).unwrap_or(Value::Null),
        "language": spec.language,
        "symbols": spec.symbols.iter().map(symbol_json).collect::<Vec<_>>(),
        "input": schema_json(&spec.input),
        "constraints": spec.constraints.iter().map(constraint_json).collect::<Vec<_>>(),
        "output": {
            "lines": serde_json::to_value(&spec.output.lines).unwrap_or(Value::Null),
            "repeat_count": opt_expr_json(spec.output.repeat_count.as_ref()),
        },
        "limits": serde_json::to_value(&spec.limits).unwrap_or(Value::Null),
        "unparsed": serde_json::to_value(&spec.unparsed).unwrap_or(Value::Null),
        "notes": spec.notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_HTML: &str = r#"<!doctype html><html><body>
<div id="task-statement">
<span class="lang"><span class="lang-ja">
<section><h3>問題文</h3><p>N 個の整数がある。</p></section>
<section><h3>制約</h3><p>1 \le N \le 100</p><p>1 \le A_i \le 10^9</p></section>
<section><h3>入力</h3><pre>N
A_1 A_2 \dots A_N</pre></section>
</span><span class="lang-en">
<section><h3>Problem Statement</h3><p>There are N integers.</p></section>
<section><h3>Constraints</h3><p>1 \le N \le 100</p></section>
<section><h3>Input</h3><pre>N
A_1 A_2 \dots A_N</pre></section>
</span></span>
</div>
<p>Time Limit: 2 sec / Memory Limit: 1024 MB</p>
</body></html>"#;

    fn html() -> StatementHtml {
        StatementHtml {
            url: "https://atcoder.jp/contests/abc351/tasks/abc351_a".to_owned(),
            body: SAMPLE_HTML.as_bytes().to_vec(),
            fetched_at: 1_700_000_000_000,
            from_cache: false,
            stale: false,
        }
    }

    #[test]
    fn spec_from_html_extracts_and_persists() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(&problem).expect("mkdir");
        let session = ac_session::session::SessionId::new("s1");
        let report =
            build_spec(Some(&session), "a", "abc351_a", &html(), None, &problem).expect("build");
        assert!(report.complete);
        assert_eq!(report.lang, "ja");
        assert!(report.spec_path.is_file());
        assert!(report.meta_path.is_file());

        let spec = load_spec(&problem).expect("load");
        assert_eq!(spec.schema_version, ac_spec::SPEC_SCHEMA_VERSION);
        assert_eq!(spec.language, "ja");
        let meta = load_spec_meta(&problem).expect("meta");
        assert_eq!(meta.task, "abc351_a");

        let got = get_spec(Some(&session), "a", Some("abc351_a"), &problem).expect("get");
        assert_eq!(
            got.spec["symbols"].as_array().map_or(0, Vec::len),
            spec.symbols.len()
        );
        assert_eq!(got.spec["language"], "ja");
        assert!(got.meta.is_some());
    }

    #[test]
    fn manual_spec_survives_reacquisition_and_keeps_official_projection() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(&problem).expect("mkdir");
        let manual_text =
            "format_version = 1\n[[symbols]]\nid = \"N\"\ndisplay = \"Count\"\ntype = \"int\"\n";
        let manual_path = problem.join("spec.toml");
        std::fs::write(&manual_path, manual_text).expect("manual spec");
        let session = ac_session::session::SessionId::new("s1");

        let first = build_spec(Some(&session), "a", "abc351_a", &html(), None, &problem)
            .expect("first build");
        assert!(first.manual.is_some());

        let changed_body = SAMPLE_HTML.replace("2 sec", "4 sec").into_bytes();
        let refreshed = StatementHtml {
            url: "https://atcoder.jp/contests/abc351/tasks/abc351_a".to_owned(),
            body: changed_body,
            fetched_at: 1_700_000_100_000,
            from_cache: false,
            stale: false,
        };
        let second = build_spec(Some(&session), "a", "abc351_a", &refreshed, None, &problem)
            .expect("refresh build");
        assert_eq!(
            std::fs::read_to_string(&manual_path).expect("manual remains"),
            manual_text
        );
        assert_eq!(
            second.manual.as_ref().expect("manual report").sha256,
            first.manual.as_ref().expect("first manual").sha256
        );

        let report = get_spec(Some(&session), "a", Some("abc351_a"), &problem).expect("get spec");
        assert_eq!(report.spec["symbols"][0]["display"], "Count");
        assert_eq!(
            report.official_spec.as_ref().expect("official")["limits"]["time_ms"],
            4000
        );
        assert_eq!(report.spec["limits"]["time_ms"], 4000);
    }

    #[test]
    fn manual_only_spec_does_not_report_a_missing_official_projection() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("local");
        std::fs::create_dir_all(&problem).expect("problem dir");
        let manual_path = problem.join("spec.toml");
        std::fs::write(
            &manual_path,
            "format_version = 1\n[[symbols]]\nid = \"N\"\ndisplay = \"Count\"\ntype = \"int\"\n",
        )
        .expect("manual spec");
        let session = ac_session::session::SessionId::new("s1");

        let report = get_spec(Some(&session), "local", None, &problem).expect("manual-only spec");

        assert!(report.spec_path.is_none());
        assert!(report.meta_path.is_none());
        assert_eq!(
            report.manual.expect("manual source").source_file,
            manual_path
        );
        assert!(report.official_spec.is_none());
    }

    #[test]
    fn load_spec_reports_missing_file() {
        let tmp = tempfile::tempdir().expect("tmp");
        let err = load_spec(tmp.path()).expect_err("missing");
        assert!(err.contains("spec build"));
    }

    #[test]
    fn solve_max_persists_bound_result() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(&problem).expect("mkdir");
        let session = ac_session::session::SessionId::new("s1");
        build_spec(Some(&session), "a", "abc351_a", &html(), None, &problem).expect("build");
        let report = solve_max(
            Some(&session),
            "a",
            Some("abc351_a"),
            &problem,
            "N",
            Some("probe"),
        )
        .expect("solve");
        assert_eq!(report.name, "probe");
        assert!(report.path.is_file());
        let persisted: MaxSolveReport =
            serde_json::from_str(&std::fs::read_to_string(&report.path).expect("read"))
                .expect("parse");
        assert_eq!(persisted.name, "probe");
    }

    #[test]
    fn solve_max_rejects_bad_cost_and_name() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(&problem).expect("mkdir");
        let session = ac_session::session::SessionId::new("s1");
        build_spec(Some(&session), "a", "abc351_a", &html(), None, &problem).expect("build");
        assert!(
            solve_max(Some(&session), "a", None, &problem, "???", None)
                .expect_err("bad cost")
                .contains("cost")
        );
        assert!(
            solve_max(Some(&session), "a", None, &problem, "N", Some("a/b"))
                .expect_err("bad name")
                .contains("name")
        );
    }

    #[test]
    fn generate_io_previews_and_writes() {
        let tmp = tempfile::tempdir().expect("tmp");
        let problem = tmp.path().join("a");
        std::fs::create_dir_all(&problem).expect("mkdir");
        let session = ac_session::session::SessionId::new("s1");
        build_spec(Some(&session), "a", "abc351_a", &html(), None, &problem).expect("build");
        let preview = generate_io(
            Some(&session),
            "a",
            None,
            &problem,
            ac_iogen::IoStyle::Token,
            false,
        )
        .expect("preview");
        assert!(preview.source.contains("fn main()"));
        assert!(!preview.written);
        assert!(preview.path.is_none());

        let written = generate_io(
            Some(&session),
            "a",
            None,
            &problem,
            ac_iogen::IoStyle::Scanner,
            true,
        )
        .expect("write");
        assert!(written.written);
        let path = written.path.expect("path");
        assert!(path.is_file());
        assert!(path.ends_with("scanner.rs"));
    }

    #[test]
    fn judge_edit_accepts_and_rejects() {
        let facts = serde_json::json!({
            "file_hash": 42,
            "style": "token",
            "consume_order": ["n"],
            "interleaved_io": false,
            "line_structured": false,
            "needs_line_tokens": false,
            "symbols": []
        });
        let plan = serde_json::json!({
            "file_hash": 42,
            "kind": { "kind": "swap_reader", "target": "scanner" },
            "expected_consume_order": ["n"],
            "schema_line_structured": false
        });
        let report = judge_edit(&facts, &plan).expect("judge");
        assert!(report.accepted);

        let stale = serde_json::json!({
            "file_hash": 43,
            "style": "token",
            "consume_order": ["n"],
            "interleaved_io": false,
            "line_structured": false,
            "needs_line_tokens": false,
            "symbols": []
        });
        let report = judge_edit(&stale, &plan).expect("judge");
        assert!(!report.accepted);
        assert!(report.rejection.unwrap().contains("hash"));
    }

    #[test]
    fn casegen_gate_rejects_partial_spec() {
        let (mut spec, _) = spec_from_html("abc351_a", SAMPLE_HTML, "1", None);
        spec.unparsed.push(ac_spec::UnparsedItem {
            section: "制約".to_owned(),
            text: "something odd".to_owned(),
            span: None,
            stage: ac_spec::UnparsedStage::Constraint,
            reason: None,
        });
        let err = require_casegen_compatible(&spec).expect_err("partial");
        assert!(err.contains("partial"));

        let (spec, _) = spec_from_html("abc351_a", SAMPLE_HTML, "1", None);
        if spec.is_complete() {
            require_casegen_compatible(&spec).expect("complete spec passes");
        }
    }
}
