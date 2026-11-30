//! Shared `BoundResult` display layer (#242, ADR-0012 D-3, AC-19).
//!
//! One renderer feeds both user-facing surfaces: the TUI source-analysis
//! screen (`tui::view` maps [`BoundLine`] onto `SpecLine` styles) and the
//! CLI `ac analyze source` report (`cli` prints [`BoundLine::text`]).
//! Keeping the formatting here is what guarantees the TUI and CLI show
//! the same meaning — problem scope, cost class (time vs space),
//! finite/`Unknown`/conditional honesty, symbolic expression, numeric
//! endpoints, and source evidence — rather than two drifting renderers.
//!
//! The layer is display-only: every fact comes from the daemon's
//! `BoundResult` JSON; nothing is recomputed or reinterpreted.

use std::fmt::Write as _;

use serde_json::Value;

fn str_of(value: &Value) -> String {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .map_or_else(|| "-".to_string(), str::to_string)
}

fn u64_str(value: &Value) -> String {
    value
        .as_u64()
        .map_or_else(|| "-".to_string(), |n| n.to_string())
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// One styled display line of a `BoundResult` rendering. The kind maps
/// 1:1 onto the TUI's `SpecLine` styles; the CLI ignores it and prints
/// [`BoundLine::text`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BoundLine {
    /// `key         value` metadata row.
    Meta(String),
    /// `== title ==` section heading.
    Section(String),
    /// Lines that must not be missed: open assumptions, unresolved
    /// items, non-sound derivations.
    Warn(String),
    /// Regular content line.
    Body(String),
}

impl BoundLine {
    /// The plain text content (what the CLI prints).
    pub(crate) fn text(&self) -> &str {
        match self {
            Self::Meta(text) | Self::Section(text) | Self::Warn(text) | Self::Body(text) => text,
        }
    }
}

fn meta(key: &str, value: impl std::fmt::Display) -> BoundLine {
    BoundLine::Meta(format!("{key:<11} {value}"))
}

/// Renders a `NumericValue` projection (`{"integer":..}` /
/// `{"decimal":..}`) as plain text.
fn numeric_text(value: &Value) -> String {
    value["integer"]
        .as_str()
        .or_else(|| value["decimal"].as_str())
        .unwrap_or("?")
        .to_string()
}

/// Renders an axis enum projection: unit variants serialize as plain
/// strings, `Custom`/`custom` payloads as `{"custom": "..."}`.
pub(crate) fn axis_label(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_string();
    }
    if let Some(map) = value.as_object() {
        if let Some((kind, payload)) = map.iter().next() {
            return format!("{kind}({})", str_of(payload));
        }
    }
    "-".to_string()
}

/// Renders an evidence/mismatch source span as `path:L:C` text. Both
/// span shapes appear on the wire: `ac-analysis` spans carry `path`,
/// `ac-frontend` spans carry a numeric `file` id.
pub(crate) fn span_text(span: &Value) -> String {
    let position = |p: &Value| format!("{}:{}", u64_str(&p["line"]), u64_str(&p["column"]));
    if let Some(path) = span["path"].as_str() {
        format!("{path}:{}", position(&span["start"]))
    } else {
        format!(
            "file {} @ {}",
            str_of(&span["file"]),
            position(&span["start"])
        )
    }
}

// ---------------------------------------------------------------------------
// BoundResult detail rendering (axes → value → witness → tail)
// ---------------------------------------------------------------------------

/// The seven guarantee axes of one `BoundResult` JSON. Non-sound
/// derivations (`estimate`/`empirical`/`unknown`) are Warn-styled so an
/// empirical margin can never read as a sound bound (ADR-0010 D-2).
pub(crate) fn axes_lines(result: &Value) -> Vec<BoundLine> {
    let derivation = result["derivation"].as_str().unwrap_or("?");
    let sound = matches!(
        derivation,
        "exact" | "upper_bound" | "lower_bound" | "interval"
    );
    let axis = |key: &str, text: String| {
        if sound {
            meta(key, text)
        } else {
            BoundLine::Warn(format!("{key:<11} {text}"))
        }
    };
    let mut lines = Vec::new();
    lines.push(axis("derivation", axis_label(&result["derivation"])));
    let domain = if result["domain"].as_str() == Some("expected") {
        result["probability_model"]["id"]
            .as_str()
            .map_or_else(|| "expected".to_string(), |id| format!("expected ({id})"))
    } else {
        axis_label(&result["domain"])
    };
    lines.push(axis("domain", domain));
    lines.push(axis("termination", axis_label(&result["termination"])));
    let coverage = &result["coverage"];
    let coverage_text = if coverage["kind"].as_str() == Some("partial") {
        format!(
            "partial (covered={}, uncovered={})",
            array(&coverage["covered"]).len(),
            array(&coverage["uncovered"]).len()
        )
    } else {
        str_of(&coverage["kind"])
    };
    lines.push(axis("coverage", coverage_text));
    lines.push(axis("validation", axis_label(&result["validation"])));
    lines.push(axis("optimization", axis_label(&result["optimization"])));
    lines.push(axis("cost_kind", axis_label(&result["cost_kind"])));
    lines
}

/// `== value ==` section of one `BoundResult`: symbolic expression and
/// its free variables, numeric endpoints, and the objective witness.
/// `wrapper` is the `max.solve` report when the result came from
/// `max.solve` (its top-level `witness` is the fallback); `None` for
/// raw `source.analyze` bound entries, which carry no wrapper.
pub(crate) fn value_lines(result: &Value, wrapper: Option<&Value>) -> Vec<BoundLine> {
    let value = &result["value"];
    let mut lines = vec![
        BoundLine::Body(String::new()),
        BoundLine::Section("== value ==".to_string()),
    ];
    if let Some(symbolic) = value["symbolic"].as_object() {
        lines.push(meta("expr", str_of(&symbolic["expression"])));
        let variables = symbolic
            .get("variables")
            .map_or(&[][..], |v| v.as_array().map_or(&[][..], Vec::as_slice));
        if !variables.is_empty() {
            let names = variables.iter().map(str_of).collect::<Vec<_>>().join(", ");
            // `ac-resource` only emits program-derived names
            // (`arg{i}`/`it{n}`/`sym{n}`); when every variable matches
            // that shape the expression is not yet correlated with spec
            // symbols and the display must say so (spike #241 §2.6).
            let unverified = variables
                .iter()
                .all(|v| v.as_str().is_some_and(is_program_symbol));
            let suffix = if unverified {
                " — program-derived; spec correlation unverified"
            } else {
                ""
            };
            lines.push(meta("vars", format!("{names}{suffix}")));
        }
        for (key, field) in [
            ("asymptotic_upper", "asymptotic_upper"),
            ("asymptotic_tight", "asymptotic_tight"),
            ("domain", "asymptotic_domain"),
        ] {
            if let Some(text) = symbolic.get(field).and_then(Value::as_str) {
                lines.push(meta(key, text));
            }
        }
    }
    for (label, field) in [
        ("value", "value"),
        ("lower", "lower"),
        ("upper", "upper"),
        ("estimate", "estimate"),
    ] {
        if !value[field].is_null() {
            lines.push(meta(label, numeric_text(&value[field])));
        }
    }
    // The objective witness lives inside `result.value`; the solver's
    // own feasible witness is the fallback when it is absent.
    let witness = value["objective_witness"]
        .as_object()
        .or_else(|| wrapper.and_then(|w| w["witness"].as_object()));
    if let Some(witness) = witness {
        lines.push(BoundLine::Body(String::new()));
        lines.push(BoundLine::Section("== witness ==".to_string()));
        for (var, val) in witness {
            lines.push(BoundLine::Body(format!("  {var} = {}", str_of(val))));
        }
    }
    lines
}

/// Whether a symbolic variable name is program-derived
/// (`arg{i}` parameter, `it{n}` loop variable, `sym{n}` fresh symbol)
/// rather than a spec symbol. Display hint only — never a semantic
/// claim.
fn is_program_symbol(name: &str) -> bool {
    ["arg", "it", "sym"].iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// One styled assumption row shared by `BoundResult` tails and the
/// `source.analyze` I/O assumptions. Open (non-discharged) states are
/// warnings — they qualify every dependent conclusion.
pub(crate) fn assumption_line(assumption: &Value) -> BoundLine {
    let state = &assumption["state"];
    let state_text = state["state"].as_str().unwrap_or("?");
    let open = state_text != "discharged";
    let text = format!(
        "  {} ({}): {} [{}]",
        str_of(&assumption["id"]),
        str_of(&assumption["tier"]),
        str_of(&assumption["predicate"]["kind"]),
        state_text
    );
    if open {
        BoundLine::Warn(text)
    } else {
        BoundLine::Body(text)
    }
}

/// Assumptions, evidence, unresolved items, and solver detail of a
/// `BoundResult`. Open assumptions and unresolved items are warnings —
/// they qualify the guarantee, never hidden. `wrapper` is the
/// `max.solve` report when present; it alone carries the solver-level
/// `detail` note.
pub(crate) fn tail_lines(result: &Value, wrapper: Option<&Value>) -> Vec<BoundLine> {
    let mut lines = Vec::new();
    let assumptions = array(&result["assumptions"]);
    if !assumptions.is_empty() {
        lines.push(BoundLine::Body(String::new()));
        lines.push(BoundLine::Section("== assumptions ==".to_string()));
        for assumption in assumptions {
            lines.push(assumption_line(assumption));
        }
    }

    let evidence = array(&result["evidence"]);
    if !evidence.is_empty() {
        lines.push(BoundLine::Body(String::new()));
        lines.push(BoundLine::Section("== evidence ==".to_string()));
        for entry in evidence {
            let mut text = format!(
                "  [{}] {}",
                str_of(&entry["kind"]),
                str_of(&entry["summary"])
            );
            if entry["span"].is_object() {
                let _ = write!(text, " — {}", span_text(&entry["span"]));
            }
            lines.push(BoundLine::Body(text));
        }
    }

    let unresolved = array(&result["unresolved"]);
    if !unresolved.is_empty() {
        lines.push(BoundLine::Body(String::new()));
        lines.push(BoundLine::Section("== unresolved ==".to_string()));
        for item in unresolved {
            lines.push(BoundLine::Warn(format!(
                "  [{}] {}",
                str_of(&item["kind"]),
                str_of(&item["description"])
            )));
        }
    }

    if let Some(detail) = wrapper
        .and_then(|w| w["detail"].as_str())
        .filter(|d| !d.is_empty())
    {
        lines.push(BoundLine::Body(String::new()));
        lines.push(BoundLine::Warn(format!("detail: {detail}")));
    }
    lines
}

/// Detail rendering of one `source.analyze` bound entry: scope/cost
/// header, the shared axes → value → witness → tail body. `index` is
/// the 0-based position inside `report.bounds` (displayed 1-based).
pub(crate) fn detail_lines(bound: &Value, index: usize) -> Vec<BoundLine> {
    let scope = bound["subject"]["scope"].as_str().unwrap_or("?");
    let summary = bound_summary(bound);
    let mut lines = vec![
        BoundLine::Body(String::new()),
        BoundLine::Section(format!("== bound #{} — {scope} ==", index + 1)),
        meta("scope", scope),
        meta(
            "cost",
            format!("{} ({})", summary.cost_kind, summary.class.label()),
        ),
    ];
    if let Some(problem) = bound["subject"]["problem"]["id"].as_str() {
        lines.push(meta("problem", problem));
    }
    lines.push(BoundLine::Body(String::new()));
    lines.extend(axes_lines(bound));
    lines.extend(value_lines(bound, None));
    lines.extend(tail_lines(bound, None));
    lines
}

// ---------------------------------------------------------------------------
// Summary → detail navigation model (#242)
// ---------------------------------------------------------------------------

/// Time-vs-space classification of a `cost_kind` (design doc §12.3:
/// time and space are separate axes and never substitute for each
/// other). Work measures (iterations, comparisons, abstract steps,
/// calls, elapsed-time estimates) are the time axis; byte quantities
/// are the space axis; anything else — including `aggregate_cardinality`,
/// an element count whose memory role is not yet pinned — stays `other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BoundClass {
    /// Execution-work measures: a proxy for elapsed time.
    Time,
    /// Memory quantities: bytes and storage footprint.
    Space,
    /// Neither axis is established for this cost kind.
    Other,
}

impl BoundClass {
    /// Short axis label shown next to the cost kind.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Time => "time",
            Self::Space => "space",
            Self::Other => "other",
        }
    }

    /// Sort rank for [`BoundSort::CostKind`]: time first, then space,
    /// then everything else.
    pub(crate) fn rank(self) -> u8 {
        match self {
            Self::Time => 0,
            Self::Space => 1,
            Self::Other => 2,
        }
    }
}

/// Cost-kind filter of the bounds browser. `All` shows every result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum BoundClassFilter {
    /// No filtering.
    #[default]
    All,
    /// Time-axis cost kinds only.
    Time,
    /// Space-axis cost kinds only.
    Space,
    /// Cost kinds outside both axes only.
    Other,
}

impl BoundClassFilter {
    /// Display label for the table title / hints.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Time => "time",
            Self::Space => "space",
            Self::Other => "other",
        }
    }

    /// Advances the filter cycle: all → time → space → other → all.
    pub(crate) fn next(self) -> Self {
        match self {
            Self::All => Self::Time,
            Self::Time => Self::Space,
            Self::Space => Self::Other,
            Self::Other => Self::All,
        }
    }

    /// Whether the filter admits results of `class`.
    pub(crate) fn matches(self, class: BoundClass) -> bool {
        match self {
            Self::All => true,
            Self::Time => class == BoundClass::Time,
            Self::Space => class == BoundClass::Space,
            Self::Other => class == BoundClass::Other,
        }
    }
}

/// Ordering of the bounds summary list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum BoundSort {
    /// The daemon's emission order (per function, stable).
    #[default]
    Report,
    /// Grouped by cost class, then cost kind, then scope.
    CostKind,
}

impl BoundSort {
    /// Display label for the table title / hints.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Report => "report order",
            Self::CostKind => "by cost kind",
        }
    }

    /// Advances the sort cycle: report → cost kind → report.
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Report => Self::CostKind,
            Self::CostKind => Self::Report,
        }
    }
}

/// The `cost_kind` wire value as a display name: unit variants are
/// `snake_case` strings, `Custom` payloads unwrap to their name.
fn cost_kind_name(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_string();
    }
    if let Some(custom) = value["custom"].as_str() {
        return custom.to_string();
    }
    axis_label(value)
}

/// Maps a cost-kind name onto its time/space axis.
fn class_of(cost_kind: &str) -> BoundClass {
    match cost_kind {
        "iteration_count"
        | "comparison_count"
        | "abstract_steps"
        | "call_count"
        | "elapsed_ms_estimate" => BoundClass::Time,
        "bytes_peak" | "bytes_allocated" => BoundClass::Space,
        _ => BoundClass::Other,
    }
}

/// Compact endpoint summary of a `BoundResult` value: `= v` for an
/// exact value, `[lo, hi]` for an interval, `≤ u` / `≥ l` for
/// one-sided bounds, `≈ e` for an unproven estimate, and `unknown`
/// when no endpoint exists. Missing endpoints are the honest
/// unbounded/`Unknown` signal — never rendered as a finite number.
fn endpoints_text(bound: &Value) -> String {
    let value = &bound["value"];
    if !value["value"].is_null() {
        return format!("= {}", numeric_text(&value["value"]));
    }
    let lower = value["lower"]
        .as_object()
        .map(|_| numeric_text(&value["lower"]));
    let upper = value["upper"]
        .as_object()
        .map(|_| numeric_text(&value["upper"]));
    match (lower, upper) {
        (Some(lo), Some(hi)) => format!("[{lo}, {hi}]"),
        (None, Some(hi)) => format!("≤ {hi}"),
        (Some(lo), None) => format!("≥ {lo}"),
        (None, None) => {
            if value["estimate"].is_null() {
                "unknown".to_string()
            } else {
                format!("≈ {} (unproven)", numeric_text(&value["estimate"]))
            }
        }
    }
}

/// Number of open (non-discharged) assumptions — the conditional
/// qualifier of a result.
fn open_assumptions(bound: &Value) -> usize {
    array(&bound["assumptions"])
        .iter()
        .filter(|a| a["state"]["state"].as_str() != Some("discharged"))
        .count()
}

/// Summary model of one `BoundResult`: everything the bounds table
/// needs plus the honesty flags (conditional, non-sound, lower-bound
/// only, program-symbol expressions).
#[derive(Debug)]
pub(crate) struct BoundSummary {
    /// `subject.scope` (e.g. `function main`, `main::alloc#0`).
    pub scope: String,
    /// Cost-kind display name (e.g. `iteration_count`).
    pub cost_kind: String,
    /// Time/space/other axis of `cost_kind`.
    pub class: BoundClass,
    /// `derivation` axis label.
    pub derivation: String,
    /// Endpoint summary (`≤ 100`, `[5, 100]`, `unknown`, …).
    pub endpoints: String,
    /// Honesty flags shown next to the row (never hidden).
    pub flags: Vec<String>,
}

/// Builds the [`BoundSummary`] of one `BoundResult` JSON.
pub(crate) fn bound_summary(bound: &Value) -> BoundSummary {
    let cost_kind = cost_kind_name(&bound["cost_kind"]);
    let class = class_of(&cost_kind);
    let derivation = axis_label(&bound["derivation"]);

    let mut flags = Vec::new();
    match derivation.as_str() {
        "unknown" => flags.push("unknown".to_string()),
        "estimate" => flags.push("estimate (not a proof)".to_string()),
        "empirical" => flags.push("empirical (not a proof)".to_string()),
        _ => {}
    }
    // A result with only a lower endpoint is a lower bound — for the
    // space axis (e.g. `bytes_peak`) that is *not* a space upper bound
    // and must never read as one (spike #241 §2.4).
    let has_lower = bound["value"]["lower"].is_object();
    let has_upper = bound["value"]["upper"].is_object() || bound["value"]["value"].is_object();
    if has_lower && !has_upper {
        flags.push("lower bound only — no upper bound".to_string());
    }
    if !has_lower && !has_upper && derivation != "unknown" {
        flags.push("no finite endpoints".to_string());
    }
    let open = open_assumptions(bound);
    if open > 0 {
        flags.push(format!(
            "conditional ({open} open assumption{})",
            if open == 1 { "" } else { "s" }
        ));
    }
    match bound["termination"].as_str() {
        Some("conditional") => flags.push("conditional termination".to_string()),
        Some("may_diverge") => flags.push("may diverge".to_string()),
        _ => {}
    }
    if bound["domain"].as_str() == Some("expected") {
        flags.push("expected value (probabilistic)".to_string());
    }
    if bound["coverage"]["kind"].as_str() == Some("partial") {
        flags.push("partial coverage".to_string());
    }
    // Spec-correlation honesty (spike #241 §2.6): an expression whose
    // every variable is program-derived (`arg{i}`/`it{n}`/`sym{n}`)
    // has not been tied back to spec symbols.
    let variables = array(&bound["value"]["symbolic"]["variables"]);
    if !variables.is_empty()
        && variables
            .iter()
            .all(|v| v.as_str().is_some_and(is_program_symbol))
    {
        flags.push("program symbols — spec link unverified".to_string());
    }

    BoundSummary {
        scope: bound["subject"]["scope"]
            .as_str()
            .unwrap_or("?")
            .to_string(),
        cost_kind,
        class,
        derivation,
        endpoints: endpoints_text(bound),
        flags,
    }
}

/// One summary-table row of a bound: `#, scope, cost (class),
/// derivation, endpoints, flags`.
pub(crate) fn summary_cells(summary: &BoundSummary, index: usize) -> Vec<String> {
    vec![
        (index + 1).to_string(),
        summary.scope.clone(),
        format!("{} ({})", summary.cost_kind, summary.class.label()),
        summary.derivation.clone(),
        summary.endpoints.clone(),
        if summary.flags.is_empty() {
            "-".to_string()
        } else {
            summary.flags.join("; ")
        },
    ]
}

/// One-line summary of a bound for non-tabular output (CLI):
/// `#1 function main · iteration_count (time) · upper_bound · ≤ 100 ·
/// conditional (1 open assumption); program symbols — spec link
/// unverified`.
pub(crate) fn summary_text(bound: &Value, index: usize) -> String {
    let summary = bound_summary(bound);
    let mut line = format!(
        "#{} {} · {} ({}) · {} · {}",
        index + 1,
        summary.scope,
        summary.cost_kind,
        summary.class.label(),
        summary.derivation,
        summary.endpoints
    );
    if !summary.flags.is_empty() {
        let _ = write!(line, " · {}", summary.flags.join("; "));
    }
    line
}
