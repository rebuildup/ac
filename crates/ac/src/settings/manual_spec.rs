//! Human-authored `spec.toml` loading and conversion to `ac-spec/1`.
//!
//! The TOML surface uses expression strings and small tagged tables. It is
//! intentionally separate from the official extraction projection so a
//! refresh can never overwrite user-authored facts.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use ac_analysis::VersionedRef;
use ac_spec::{
    ChoiceArm, Constraint, Encoding, Expr, FactProvenance, IndexRange, OutputLine, OutputSpec,
    ProblemSpec, RelOp, ResourceLimits, SPEC_SCHEMA_VERSION, Schema, Symbol, SymbolType,
    UnparsedItem, UnparsedStage, VerificationState,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use toml::Value;

const MANUAL_FORMAT_VERSION: i64 = 1;

#[derive(Clone, Debug, Serialize)]
pub struct SampleReference {
    pub name: String,
    pub input: PathBuf,
    pub output: PathBuf,
}

#[derive(Clone, Debug)]
pub struct ManualSpec {
    pub spec: ProblemSpec,
    pub source_file: PathBuf,
    pub sha256: String,
    pub samples: Vec<SampleReference>,
}

#[derive(Clone, Debug)]
pub struct ResolvedSpec {
    pub effective: ProblemSpec,
    pub official: Option<ProblemSpec>,
    pub manual: Option<ManualSpec>,
    pub conflicts: Vec<String>,
}

struct ManualFields {
    problem_id: String,
    language: String,
    symbols: Option<Vec<Symbol>>,
    input: Option<Schema>,
    constraints: Option<Vec<Constraint>>,
    output: Option<OutputSpec>,
    samples: Vec<SampleReference>,
    unparsed: Vec<UnparsedItem>,
}

/// Loads a manually authored spec, validating its project-local path and
/// retaining unsupported declarations as explicit `unparsed` facts.
pub fn load(
    unit_root: &Path,
    official: Option<&ProblemSpec>,
) -> Result<Option<ManualSpec>, String> {
    let path = unit_root.join("spec.toml");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("cannot read {}: {err}", path.display())),
    };
    let root = std::fs::canonicalize(unit_root)
        .map_err(|err| format!("cannot resolve work unit {}: {err}", unit_root.display()))?;
    let canonical = std::fs::canonicalize(&path)
        .map_err(|err| format!("cannot resolve {}: {err}", path.display()))?;
    if !canonical.starts_with(&root) || !canonical.is_file() {
        return Err(format!(
            "{} must be a regular file inside the work unit",
            path.display()
        ));
    }
    let text = String::from_utf8(bytes.clone())
        .map_err(|err| format!("{} is not UTF-8: {err}", path.display()))?;
    let value: Value =
        toml::from_str(&text).map_err(|err| format!("invalid {}: {err}", path.display()))?;
    let table = value
        .as_table()
        .ok_or_else(|| format!("{} must contain a TOML table", path.display()))?;
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let provenance = manual_provenance(&path, &hash);
    let fields = parse_manual_fields(table, unit_root, official, &provenance);
    Ok(Some(build_manual_spec(
        path,
        hash,
        fields,
        official,
        &provenance,
    )))
}

fn parse_manual_fields(
    table: &toml::map::Map<String, Value>,
    unit_root: &Path,
    official: Option<&ProblemSpec>,
    provenance: &FactProvenance,
) -> ManualFields {
    let mut unparsed = Vec::new();
    record_unknown(
        table,
        &[
            "format_version",
            "problem",
            "language",
            "symbols",
            "input",
            "constraints",
            "output",
            "samples",
        ],
        "",
        &mut unparsed,
    );
    match table.get("format_version").and_then(Value::as_integer) {
        Some(MANUAL_FORMAT_VERSION) => {}
        Some(version) => unsupported(
            "format_version",
            &version.to_string(),
            "unsupported manual spec format",
            &mut unparsed,
        ),
        None => unsupported(
            "format_version",
            "(missing)",
            "required version is `1`",
            &mut unparsed,
        ),
    }
    for (field, reason) in [
        ("symbols", "manual spec has no declared symbols"),
        ("input", "manual spec has no input format"),
        (
            "constraints",
            "manual spec does not declare whether constraints are empty",
        ),
        ("output", "manual spec has no output format"),
    ] {
        if !table.contains_key(field) {
            unsupported(field, "(missing)", reason, &mut unparsed);
        }
    }
    let problem_id = table
        .get("problem")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| official.map(|spec| spec.problem.id.clone()))
        .unwrap_or_else(|| {
            unit_root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("local")
                .to_owned()
        });
    let language = table
        .get("language")
        .and_then(Value::as_str)
        .unwrap_or("manual")
        .to_owned();
    let symbols = table
        .get("symbols")
        .map(|value| parse_symbols(value, provenance, &mut unparsed));
    let input = table
        .get("input")
        .map(|value| parse_schema(value, "input", provenance, &mut unparsed));
    let constraints = table
        .get("constraints")
        .map(|value| parse_constraints(value, "constraints", provenance, &mut unparsed));
    let output = table
        .get("output")
        .map(|value| parse_output(value, provenance, &mut unparsed));
    let samples = table
        .get("samples")
        .map(|value| parse_samples(value, unit_root, &mut unparsed))
        .unwrap_or_default();
    ManualFields {
        problem_id,
        language,
        symbols,
        input,
        constraints,
        output,
        samples,
        unparsed,
    }
}

fn build_manual_spec(
    path: PathBuf,
    hash: String,
    fields: ManualFields,
    official: Option<&ProblemSpec>,
    provenance: &FactProvenance,
) -> ManualSpec {
    let mut manual = ProblemSpec {
        schema_version: SPEC_SCHEMA_VERSION.to_owned(),
        problem: VersionedRef {
            id: fields.problem_id.clone(),
            version: "manual".to_owned(),
            digest: Some(hash.clone()),
        },
        language: fields.language.clone(),
        symbols: fields.symbols.clone().unwrap_or_default(),
        input: fields
            .input
            .clone()
            .unwrap_or_else(|| unknown_schema("input format was not specified", provenance)),
        constraints: fields.constraints.clone().unwrap_or_default(),
        output: fields.output.clone().unwrap_or_default(),
        limits: ResourceLimits::default(),
        unparsed: fields.unparsed.clone(),
        notes: vec![format!("manual spec: {}", path.display())],
    };
    if let Some(official) = official {
        manual = overlay_official(official, &fields, &hash, &path);
    }
    ManualSpec {
        spec: manual,
        source_file: path,
        sha256: hash,
        samples: fields.samples,
    }
}

fn overlay_official(
    official: &ProblemSpec,
    fields: &ManualFields,
    hash: &str,
    path: &Path,
) -> ProblemSpec {
    let mut effective = official.clone();
    if let Some(symbols) = &fields.symbols {
        effective.symbols.clone_from(symbols);
    }
    if let Some(input) = &fields.input {
        effective.input.clone_from(input);
    }
    if let Some(constraints) = &fields.constraints {
        effective.constraints.clone_from(constraints);
    }
    if let Some(output) = &fields.output {
        effective.output.clone_from(output);
    }
    effective.problem.version = String::from("manual-overlay");
    effective.problem.digest = Some(hash.to_owned());
    effective.language.clone_from(&fields.language);
    effective.unparsed.retain(|item| {
        let manual_overrode = match item.stage {
            UnparsedStage::Format => fields.input.is_some(),
            UnparsedStage::Constraint => fields.constraints.is_some(),
            UnparsedStage::Output => fields.output.is_some(),
            UnparsedStage::Manual => false,
        };
        !manual_overrode
    });
    effective.unparsed.extend(fields.unparsed.clone());
    effective
        .notes
        .push(format!("manual overlay: {}", path.display()));
    effective
}

/// Combines official extraction and manual input while keeping both sources
/// available for inspection. A manual file is the explicit overlay source.
pub fn resolve(unit_root: &Path, official: Option<ProblemSpec>) -> Result<ResolvedSpec, String> {
    let manual = load(unit_root, official.as_ref())?;
    let effective = manual
        .as_ref()
        .map(|m| m.spec.clone())
        .or_else(|| official.clone())
        .ok_or_else(|| {
            format!(
                "no spec.toml or persisted spec at {}; add a manual spec or run `ac analyze spec build`",
                unit_root.display()
            )
        })?;
    let conflicts = match (&official, &manual) {
        (Some(official), Some(manual)) => symbol_conflicts(official, &manual.spec),
        _ => Vec::new(),
    };
    Ok(ResolvedSpec {
        effective,
        official,
        manual,
        conflicts,
    })
}

fn manual_provenance(path: &Path, hash: &str) -> FactProvenance {
    FactProvenance {
        source: VersionedRef {
            id: path.display().to_string(),
            version: "manual".to_owned(),
            digest: Some(hash.to_owned()),
        },
        span: None,
        extractor: VersionedRef {
            id: "ac-spec/manual".to_owned(),
            version: "1".to_owned(),
            digest: None,
        },
        method: ac_spec::ExtractionMethod::Manual,
        verification: VerificationState::Verified,
    }
}

fn parse_symbols(
    value: &Value,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Vec<Symbol> {
    let Some(items) = value.as_array() else {
        unsupported(
            "symbols",
            &value.to_string(),
            "expected an array of tables",
            unparsed,
        );
        return Vec::new();
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| parse_symbol(item, index, provenance, unparsed))
        .collect()
}

fn parse_symbol(
    item: &Value,
    index: usize,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Symbol {
    let path = format!("symbols[{index}]");
    let Some(table) = item.as_table() else {
        unsupported(&path, &item.to_string(), "expected a table", unparsed);
        return Symbol {
            id: format!("unknown_{index}"),
            display: format!("unknown_{index}"),
            ty: SymbolType::Unknown,
            provenance: Some(provenance.clone()),
        };
    };
    record_unknown(table, &["id", "display", "type"], &path, unparsed);
    let id = table.get("id").and_then(Value::as_str).unwrap_or("");
    let display = table.get("display").and_then(Value::as_str).unwrap_or("");
    if id.is_empty() || display.is_empty() {
        unsupported(
            &path,
            &item.to_string(),
            "symbol requires non-empty `id` and `display`",
            unparsed,
        );
    }
    let ty = parse_symbol_type(table.get("type"), &path, unparsed);
    Symbol {
        id: if id.is_empty() {
            format!("unknown_{index}")
        } else {
            id.to_owned()
        },
        display: if display.is_empty() {
            format!("unknown_{index}")
        } else {
            display.to_owned()
        },
        ty,
        provenance: Some(provenance.clone()),
    }
}

fn parse_symbol_type(
    value: Option<&Value>,
    path: &str,
    unparsed: &mut Vec<UnparsedItem>,
) -> SymbolType {
    match value.and_then(Value::as_str).unwrap_or("unknown") {
        "int" | "integer" => SymbolType::Int,
        "string" => SymbolType::String {
            len: None,
            alphabet: None,
        },
        "unknown" => SymbolType::Unknown,
        raw => {
            unsupported(
                &format!("{path}.type"),
                raw,
                "raw type is not represented by ac-spec/1",
                unparsed,
            );
            SymbolType::Unknown
        }
    }
}

fn parse_schema(
    value: &Value,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Schema {
    let Some(table) = value.as_table() else {
        return unknown_schema_with_reason(
            value,
            path,
            "expected an input schema table",
            provenance,
            unparsed,
        );
    };
    match table.get("kind").and_then(Value::as_str).unwrap_or("") {
        "scalar" => parse_scalar_schema(table, path, provenance, unparsed),
        "record" => parse_record_schema(table, path, provenance, unparsed),
        "sequence" => parse_sequence_schema(table, path, provenance, unparsed),
        "repeat" => parse_repeat_schema(value, table, path, provenance, unparsed),
        "line" => parse_body_schema(value, table, path, provenance, unparsed, true),
        "until_eof" => parse_body_schema(value, table, path, provenance, unparsed, false),
        "choice" => parse_choice_schema(table, path, provenance, unparsed),
        "unknown" => parse_unknown_schema(value, table, path, provenance, unparsed),
        _ => unknown_schema_with_reason(
            value,
            path,
            "unsupported input schema kind",
            provenance,
            unparsed,
        ),
    }
}

fn parse_scalar_schema(
    table: &toml::map::Map<String, Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Schema {
    record_unknown(table, &["kind", "symbol", "encoding"], path, unparsed);
    let symbol = table.get("symbol").and_then(Value::as_str).unwrap_or("");
    if symbol.is_empty() {
        unsupported(
            path,
            "(missing symbol)",
            "scalar requires a symbol id",
            unparsed,
        );
    }
    let encoding = match table
        .get("encoding")
        .and_then(Value::as_str)
        .unwrap_or("integer")
    {
        "integer" => Encoding::Integer,
        "whitespace" => Encoding::Whitespace,
        "line" => Encoding::Line,
        "string" => Encoding::String,
        other => {
            unsupported(
                &format!("{path}.encoding"),
                other,
                "unknown token encoding",
                unparsed,
            );
            Encoding::Whitespace
        }
    };
    Schema::Scalar {
        symbol: symbol.to_owned(),
        encoding,
        provenance: Some(provenance.clone()),
    }
}

fn parse_record_schema(
    table: &toml::map::Map<String, Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Schema {
    record_unknown(table, &["kind", "fields"], path, unparsed);
    let fields = parse_schema_list(
        table.get("fields"),
        &format!("{path}.fields"),
        provenance,
        unparsed,
    );
    Schema::Record {
        fields,
        provenance: Some(provenance.clone()),
    }
}

fn parse_sequence_schema(
    table: &toml::map::Map<String, Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Schema {
    record_unknown(table, &["kind", "items"], path, unparsed);
    let items = parse_schema_list(
        table.get("items"),
        &format!("{path}.items"),
        provenance,
        unparsed,
    );
    Schema::Sequence {
        items,
        provenance: Some(provenance.clone()),
    }
}

fn parse_schema_list(
    value: Option<&Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Vec<Schema> {
    let Some(values) = value.and_then(Value::as_array) else {
        unsupported(
            path,
            "(missing or invalid)",
            "schema requires an array",
            unparsed,
        );
        return vec![Schema::Unknown {
            note: format!("{path} is missing or invalid"),
            evidence: Vec::new(),
            provenance: Some(provenance.clone()),
        }];
    };
    values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            parse_schema(value, &format!("{path}[{index}]"), provenance, unparsed)
        })
        .collect()
}

fn parse_repeat_schema(
    value: &Value,
    table: &toml::map::Map<String, Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Schema {
    record_unknown(table, &["kind", "count", "index", "body"], path, unparsed);
    let Some(count) = table
        .get("count")
        .and_then(|v| parse_expr(v, &format!("{path}.count"), unparsed))
    else {
        return unknown_schema_with_reason(
            value,
            path,
            "repeat requires a supported `count` expression",
            provenance,
            unparsed,
        );
    };
    let Some(body_value) = table.get("body") else {
        return unknown_schema_with_reason(
            value,
            path,
            "repeat requires `body`",
            provenance,
            unparsed,
        );
    };
    let index = table
        .get("index")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let body = parse_schema(body_value, &format!("{path}.body"), provenance, unparsed);
    Schema::Repeat {
        count,
        index,
        body: Box::new(body),
        provenance: Some(provenance.clone()),
    }
}

fn parse_body_schema(
    value: &Value,
    table: &toml::map::Map<String, Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
    is_line: bool,
) -> Schema {
    record_unknown(table, &["kind", "body"], path, unparsed);
    let Some(body_value) = table.get("body") else {
        return unknown_schema_with_reason(
            value,
            path,
            "schema requires `body`",
            provenance,
            unparsed,
        );
    };
    let body = Box::new(parse_schema(
        body_value,
        &format!("{path}.body"),
        provenance,
        unparsed,
    ));
    if is_line {
        Schema::Line {
            body,
            provenance: Some(provenance.clone()),
        }
    } else {
        Schema::UntilEof {
            body,
            provenance: Some(provenance.clone()),
        }
    }
}

fn parse_choice_schema(
    table: &toml::map::Map<String, Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Schema {
    record_unknown(table, &["kind", "arms"], path, unparsed);
    let Some(values) = table.get("arms").and_then(Value::as_array) else {
        return unknown_schema_with_reason(
            &Value::Table(table.clone()),
            path,
            "choice requires an `arms` array",
            provenance,
            unparsed,
        );
    };
    let arms = values
        .iter()
        .enumerate()
        .filter_map(|(index, value)| parse_choice_arm(value, index, path, provenance, unparsed))
        .collect();
    Schema::Choice {
        arms,
        provenance: Some(provenance.clone()),
    }
}

fn parse_choice_arm(
    value: &Value,
    index: usize,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Option<ChoiceArm> {
    let arm_path = format!("{path}.arms[{index}]");
    let Some(arm) = value.as_table() else {
        unsupported(
            &arm_path,
            &value.to_string(),
            "expected choice-arm table",
            unparsed,
        );
        return None;
    };
    record_unknown(arm, &["value", "body"], &arm_path, unparsed);
    let Some(raw_value) = arm.get("value") else {
        unsupported(
            &arm_path,
            "(missing)",
            "choice arm requires value",
            unparsed,
        );
        return None;
    };
    let discriminant = parse_expr(raw_value, &format!("{arm_path}.value"), unparsed)?;
    let Some(body_value) = arm.get("body") else {
        unsupported(&arm_path, "(missing)", "choice arm requires body", unparsed);
        return None;
    };
    let body = parse_schema(
        body_value,
        &format!("{arm_path}.body"),
        provenance,
        unparsed,
    );
    Some(ChoiceArm {
        value: discriminant,
        body,
    })
}

fn parse_unknown_schema(
    value: &Value,
    table: &toml::map::Map<String, Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Schema {
    record_unknown(table, &["kind", "note"], path, unparsed);
    let note = table
        .get("note")
        .and_then(Value::as_str)
        .unwrap_or("manual unknown input section")
        .to_owned();
    unsupported(path, &value.to_string(), &note, unparsed);
    Schema::Unknown {
        note,
        evidence: Vec::new(),
        provenance: Some(provenance.clone()),
    }
}

fn parse_constraints(
    value: &Value,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Vec<Constraint> {
    let Some(items) = value.as_array() else {
        unsupported(
            path,
            &value.to_string(),
            "expected an array of constraint tables",
            unparsed,
        );
        return vec![unknown_constraint(
            "constraints must be an array",
            value,
            path,
            provenance,
            unparsed,
        )];
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            parse_constraint(item, &format!("{path}[{index}]"), provenance, unparsed)
        })
        .collect()
}

fn parse_constraint(
    value: &Value,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Constraint {
    let Some(table) = value.as_table() else {
        return unknown_constraint(
            "constraint must be a table",
            value,
            path,
            provenance,
            unparsed,
        );
    };
    match table.get("kind").and_then(Value::as_str).unwrap_or("") {
        "compare" => parse_compare_constraint(value, table, path, provenance, unparsed),
        "and" => parse_logic_constraint(table, path, provenance, unparsed, true),
        "or" => parse_logic_constraint(table, path, provenance, unparsed, false),
        "implies" => parse_implies_constraint(value, table, path, provenance, unparsed),
        "forall" => parse_forall_constraint(value, table, path, provenance, unparsed),
        "domain" => parse_domain_constraint(table, path, provenance, unparsed),
        "unknown" => parse_unknown_constraint(value, table, path, provenance, unparsed),
        _ => unknown_constraint(
            "unsupported constraint kind",
            value,
            path,
            provenance,
            unparsed,
        ),
    }
}

fn parse_compare_constraint(
    value: &Value,
    table: &toml::map::Map<String, Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Constraint {
    record_unknown(table, &["kind", "lhs", "op", "rhs"], path, unparsed);
    let lhs = table
        .get("lhs")
        .and_then(|v| parse_expr(v, &format!("{path}.lhs"), unparsed));
    let rhs = table
        .get("rhs")
        .and_then(|v| parse_expr(v, &format!("{path}.rhs"), unparsed));
    let (Some(lhs), Some(rhs)) = (lhs, rhs) else {
        return unknown_constraint(
            "comparison expression is unsupported",
            value,
            path,
            provenance,
            unparsed,
        );
    };
    let op = match table.get("op").and_then(Value::as_str).unwrap_or("") {
        "lt" => RelOp::Lt,
        "le" => RelOp::Le,
        "gt" => RelOp::Gt,
        "ge" => RelOp::Ge,
        "eq" => RelOp::Eq,
        "ne" => RelOp::Ne,
        raw => {
            return unknown_constraint(
                "comparison operator is unsupported",
                &Value::String(raw.to_owned()),
                &format!("{path}.op"),
                provenance,
                unparsed,
            );
        }
    };
    Constraint::Compare {
        lhs,
        op,
        rhs,
        provenance: Some(provenance.clone()),
    }
}

fn parse_logic_constraint(
    table: &toml::map::Map<String, Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
    is_and: bool,
) -> Constraint {
    record_unknown(table, &["kind", "items"], path, unparsed);
    let items = table
        .get("items")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    parse_constraint(
                        value,
                        &format!("{path}.items[{index}]"),
                        provenance,
                        unparsed,
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    if is_and {
        Constraint::And {
            items,
            provenance: Some(provenance.clone()),
        }
    } else {
        Constraint::Or {
            items,
            provenance: Some(provenance.clone()),
        }
    }
}

fn parse_implies_constraint(
    value: &Value,
    table: &toml::map::Map<String, Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Constraint {
    record_unknown(table, &["kind", "antecedent", "consequent"], path, unparsed);
    let (Some(antecedent), Some(consequent)) = (table.get("antecedent"), table.get("consequent"))
    else {
        return unknown_constraint(
            "implication requires antecedent and consequent",
            value,
            path,
            provenance,
            unparsed,
        );
    };
    Constraint::Implies {
        antecedent: Box::new(parse_constraint(
            antecedent,
            &format!("{path}.antecedent"),
            provenance,
            unparsed,
        )),
        consequent: Box::new(parse_constraint(
            consequent,
            &format!("{path}.consequent"),
            provenance,
            unparsed,
        )),
        provenance: Some(provenance.clone()),
    }
}

fn parse_forall_constraint(
    value: &Value,
    table: &toml::map::Map<String, Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Constraint {
    record_unknown(table, &["kind", "binders", "predicate"], path, unparsed);
    let binders = table
        .get("binders")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| parse_index_range(item, index, path, unparsed))
                .collect()
        })
        .unwrap_or_default();
    let Some(predicate) = table.get("predicate") else {
        return unknown_constraint(
            "forall requires predicate",
            value,
            path,
            provenance,
            unparsed,
        );
    };
    Constraint::ForAll {
        binders,
        predicate: Box::new(parse_constraint(
            predicate,
            &format!("{path}.predicate"),
            provenance,
            unparsed,
        )),
        provenance: Some(provenance.clone()),
    }
}

fn parse_index_range(
    value: &Value,
    index: usize,
    path: &str,
    unparsed: &mut Vec<UnparsedItem>,
) -> Option<IndexRange> {
    let item_path = format!("{path}.binders[{index}]");
    let Some(table) = value.as_table() else {
        unsupported(
            &item_path,
            &value.to_string(),
            "expected an index-range table",
            unparsed,
        );
        return None;
    };
    record_unknown(
        table,
        &["var", "lo", "hi", "lo_exclusive", "hi_exclusive"],
        &item_path,
        unparsed,
    );
    let (Some(var), Some(lo), Some(hi)) = (
        table.get("var").and_then(Value::as_str),
        table.get("lo"),
        table.get("hi"),
    ) else {
        unsupported(
            &item_path,
            &value.to_string(),
            "index range requires var, lo, and hi",
            unparsed,
        );
        return None;
    };
    Some(IndexRange {
        var: var.to_owned(),
        lo: parse_expr(lo, &format!("{item_path}.lo"), unparsed)?,
        lo_exclusive: table
            .get("lo_exclusive")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        hi: parse_expr(hi, &format!("{item_path}.hi"), unparsed)?,
        hi_exclusive: table
            .get("hi_exclusive")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn parse_domain_constraint(
    table: &toml::map::Map<String, Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Constraint {
    record_unknown(table, &["kind", "symbol", "values"], path, unparsed);
    let symbol = table
        .get("symbol")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let values = table
        .get("values")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .enumerate()
                .filter_map(|(index, value)| {
                    parse_expr(value, &format!("{path}.values[{index}]"), unparsed)
                })
                .collect()
        })
        .unwrap_or_default();
    Constraint::Domain {
        symbol,
        values,
        provenance: Some(provenance.clone()),
    }
}

fn parse_unknown_constraint(
    value: &Value,
    table: &toml::map::Map<String, Value>,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Constraint {
    record_unknown(table, &["kind", "note"], path, unparsed);
    let note = table
        .get("note")
        .and_then(Value::as_str)
        .unwrap_or("manual unknown constraint")
        .to_owned();
    unsupported(path, &value.to_string(), &note, unparsed);
    Constraint::Unknown {
        note,
        evidence: Vec::new(),
        provenance: Some(provenance.clone()),
    }
}

fn parse_output(
    value: &Value,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> OutputSpec {
    let Some(table) = value.as_table() else {
        unsupported("output", &value.to_string(), "expected a table", unparsed);
        return OutputSpec::default();
    };
    record_unknown(table, &["lines", "repeat_count"], "output", unparsed);
    let lines = table
        .get("lines")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|line| {
                    line.as_str().map(|text| OutputLine {
                        text: text.to_owned(),
                        span: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let repeat_count = table
        .get("repeat_count")
        .and_then(|v| parse_expr(v, "output.repeat_count", unparsed));
    let _ = provenance;
    OutputSpec {
        lines,
        repeat_count,
    }
}

fn parse_samples(
    value: &Value,
    unit_root: &Path,
    unparsed: &mut Vec<UnparsedItem>,
) -> Vec<SampleReference> {
    let Some(items) = value.as_array() else {
        unsupported(
            "samples",
            &value.to_string(),
            "expected an array of sample references",
            unparsed,
        );
        return Vec::new();
    };
    items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| {
            let path = format!("samples[{i}]");
            let Some(table) = item.as_table() else {
                unsupported(&path, &item.to_string(), "expected a table", unparsed);
                return None;
            };
            record_unknown(table, &["name", "input", "output"], &path, unparsed);
            let (Some(name), Some(input), Some(output)) = (
                table.get("name").and_then(Value::as_str),
                table.get("input").and_then(Value::as_str),
                table.get("output").and_then(Value::as_str),
            ) else {
                unsupported(
                    &path,
                    &item.to_string(),
                    "sample reference requires name, input, and output",
                    unparsed,
                );
                return None;
            };
            let input = safe_local_path(unit_root, input);
            let output = safe_local_path(unit_root, output);
            if let (Some(input), Some(output)) = (input, output) {
                Some(SampleReference {
                    name: name.to_owned(),
                    input,
                    output,
                })
            } else {
                unsupported(
                    &path,
                    &item.to_string(),
                    "sample paths must stay inside the work unit",
                    unparsed,
                );
                None
            }
        })
        .collect()
}

fn safe_local_path(root: &Path, path: &str) -> Option<PathBuf> {
    let rel = Path::new(path);
    if rel.is_absolute() || rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    let resolved = root.join(rel);
    let canonical_root = std::fs::canonicalize(root).ok()?;
    let canonical_path = std::fs::canonicalize(&resolved).ok()?;
    canonical_path
        .starts_with(canonical_root)
        .then_some(rel.to_path_buf())
}

fn parse_expr(value: &Value, path: &str, unparsed: &mut Vec<UnparsedItem>) -> Option<Expr> {
    let Some(text) = value.as_str() else {
        unsupported(
            path,
            &value.to_string(),
            "expression must be a string",
            unparsed,
        );
        return None;
    };
    match Expr::parse(text) {
        Ok(expr) => Some(expr),
        Err(err) => {
            unsupported(
                path,
                text,
                &format!("expression is unsupported: {err}"),
                unparsed,
            );
            None
        }
    }
}

fn unknown_schema(note: &str, provenance: &FactProvenance) -> Schema {
    Schema::Unknown {
        note: note.to_owned(),
        evidence: Vec::new(),
        provenance: Some(provenance.clone()),
    }
}

fn unknown_schema_with_reason(
    value: &Value,
    path: &str,
    reason: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Schema {
    unsupported(path, &value.to_string(), reason, unparsed);
    Schema::Unknown {
        note: reason.to_owned(),
        evidence: Vec::new(),
        provenance: Some(provenance.clone()),
    }
}

fn unknown_constraint(
    note: &str,
    value: &Value,
    path: &str,
    provenance: &FactProvenance,
    unparsed: &mut Vec<UnparsedItem>,
) -> Constraint {
    unsupported(path, &value.to_string(), note, unparsed);
    Constraint::Unknown {
        note: format!("{path}: {note}; {value}"),
        evidence: Vec::new(),
        provenance: Some(provenance.clone()),
    }
}

fn record_unknown(
    table: &toml::map::Map<String, Value>,
    allowed: &[&str],
    path: &str,
    unparsed: &mut Vec<UnparsedItem>,
) {
    let allowed: BTreeSet<&str> = allowed.iter().copied().collect();
    for (key, value) in table {
        if !allowed.contains(key.as_str()) {
            let key_path = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            let reason = if key == "limits" {
                "resource overrides belong in problem.toml [limits]"
            } else {
                "unsupported manual spec field; original value remains in spec.toml"
            };
            unsupported(&key_path, &value.to_string(), reason, unparsed);
        }
    }
}

fn unsupported(path: &str, value: &str, reason: &str, unparsed: &mut Vec<UnparsedItem>) {
    unparsed.push(UnparsedItem {
        section: "manual".to_owned(),
        text: format!("{path} = {value}"),
        span: None,
        stage: UnparsedStage::Manual,
        reason: Some(reason.to_owned()),
    });
}

fn symbol_conflicts(official: &ProblemSpec, manual: &ProblemSpec) -> Vec<String> {
    let mut conflicts = Vec::new();
    for user_symbol in &manual.symbols {
        if let Some(fact) = official.symbols.iter().find(|s| s.id == user_symbol.id) {
            if fact.display != user_symbol.display || fact.ty != user_symbol.ty {
                conflicts.push(format!(
                    "symbol `{}` differs: official display/type `{}`/{:?}, manual `{}`/{:?}",
                    fact.id, fact.display, fact.ty, user_symbol.display, user_symbol.ty
                ));
            }
        }
    }
    conflicts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_manual_spec_and_preserves_unsupported_values() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(temp.path().join("testcases/samples")).expect("sample dir");
        std::fs::write(temp.path().join("testcases/samples/1.in"), "1\n").expect("input");
        std::fs::write(temp.path().join("testcases/samples/1.out"), "1\n").expect("output");
        std::fs::write(temp.path().join("spec.toml"), r#"
format_version = 1
problem = "abc123_a"
[[symbols]]
id = "N"
display = "N"
type = "int"
[[symbols]]
id = "X"
display = "X_i"
type = "float"
[input]
kind = "sequence"
items = [{ kind = "scalar", symbol = "N", encoding = "integer" }, { kind = "repeat", count = "N", index = "i", body = { kind = "scalar", symbol = "X", encoding = "whitespace" } }]
[[constraints]]
kind = "compare"
lhs = "1"
op = "le"
rhs = "N"
[output]
lines = ["answer"]
[[samples]]
name = "sample-1"
input = "testcases/samples/1.in"
output = "testcases/samples/1.out"
[unsupported]
multidimensional_type = "matrix"
"#).expect("manual spec");
        let manual = load(temp.path(), None).expect("load").expect("exists");
        assert_eq!(manual.spec.schema_version, SPEC_SCHEMA_VERSION);
        assert_eq!(manual.spec.symbols[0].ty, SymbolType::Int);
        assert_eq!(manual.spec.symbols[1].ty, SymbolType::Unknown);
        assert_eq!(manual.spec.constraints.len(), 1);
        assert_eq!(manual.samples.len(), 1);
        assert!(
            manual
                .spec
                .unparsed
                .iter()
                .any(|u| u.text.contains("float"))
        );
        assert!(
            manual
                .spec
                .unparsed
                .iter()
                .any(|u| u.text.contains("multidimensional_type"))
        );
        assert_eq!(
            manual.spec.symbols[0]
                .provenance
                .as_ref()
                .expect("provenance")
                .method,
            ac_spec::ExtractionMethod::Manual
        );
    }

    #[test]
    fn manual_values_overlay_official_facts_without_losing_origin_or_conflicts() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            temp.path().join("spec.toml"),
            r#"
format_version = 1
[[symbols]]
id = "N"
display = "Count"
type = "int"
"#,
        )
        .expect("manual spec");
        let official = ProblemSpec {
            schema_version: SPEC_SCHEMA_VERSION.to_owned(),
            problem: VersionedRef {
                id: "abc123_a".to_owned(),
                version: "official".to_owned(),
                digest: None,
            },
            language: "en".to_owned(),
            symbols: vec![Symbol {
                id: "N".to_owned(),
                display: "N".to_owned(),
                ty: SymbolType::Int,
                provenance: None,
            }],
            input: Schema::Unknown {
                note: "official input".to_owned(),
                evidence: Vec::new(),
                provenance: None,
            },
            constraints: Vec::new(),
            output: OutputSpec::default(),
            limits: ResourceLimits::default(),
            unparsed: Vec::new(),
            notes: Vec::new(),
        };
        let resolved = resolve(temp.path(), Some(official)).expect("resolve");
        assert_eq!(resolved.effective.symbols[0].display, "Count");
        assert!(matches!(resolved.effective.input, Schema::Unknown { .. }));
        assert_eq!(resolved.conflicts.len(), 1);
        assert!(resolved.official.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn manual_spec_path_cannot_escape_unit() {
        let temp = tempfile::tempdir().expect("tempdir");
        let unit = temp.path().join("unit");
        std::fs::create_dir_all(&unit).expect("unit");
        #[cfg(unix)]
        std::os::unix::fs::symlink(temp.path().join("outside.toml"), unit.join("spec.toml"))
            .expect("symlink");
        std::fs::write(temp.path().join("outside.toml"), "format_version=1\n").expect("outside");
        assert!(
            load(&unit, None)
                .unwrap_err()
                .contains("inside the work unit")
        );
    }

    #[test]
    fn manual_sample_references_cannot_escape_unit() {
        let temp = tempfile::tempdir().expect("tempdir");
        let unit = temp.path().join("unit");
        std::fs::create_dir_all(&unit).expect("unit");
        std::fs::write(temp.path().join("outside.in"), "input\n").expect("outside input");
        std::fs::write(temp.path().join("outside.out"), "output\n").expect("outside output");
        std::fs::write(
            unit.join("spec.toml"),
            "format_version = 1\n\
             [[samples]]\nname = \"escape\"\ninput = \"../outside.in\"\n\
             output = \"../outside.out\"\n",
        )
        .expect("manual spec");

        let manual = load(&unit, None).expect("load").expect("manual spec");
        assert!(manual.samples.is_empty());
        assert!(
            manual
                .spec
                .unparsed
                .iter()
                .any(|item| item.reason.as_deref()
                    == Some("sample paths must stay inside the work unit"))
        );
    }
}
