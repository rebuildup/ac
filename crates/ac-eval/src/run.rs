//! RA2-5 corpus evaluation driver (#202).
//!
//! Replicates `ac analyze source`'s library pipeline
//! (`crates/ac/src/source_analysis.rs::analyze_problem_source` +
//! `assemble_source_report`) with per-stage wall-clock timing so each
//! stage's cost — and any non-termination — is attributable. The daemon
//! CLI path is used for the vertical sample; bulk measurement goes
//! through this driver because `ac-resource` does not terminate on real
//! Charon output within practical budgets (see the spike doc).
//!
//! Invoked as `ac-eval run <problem_dir> <task_id> <out.json>`.
//! Env: `AC_CHARON` selects the Charon binary (same as the extractor).

use std::path::Path;
use std::time::Instant;

use ac_llbc_extract::{ExtractionRequest, Extractor, SnapshotKind, SourceSnapshot};
use serde_json::{Value, json};

const EXCLUDED_DIRS: &[&str] = &["target", "analysis", "testcases", ".git"];

fn is_snapshot_file(name: &str) -> bool {
    matches!(name, "Cargo.toml" | "Cargo.lock" | "build.rs")
        || Path::new(name).extension().is_some_and(|ext| ext == "rs")
}

fn collect(root: &Path, dir: &Path, files: &mut Vec<(String, Vec<u8>)>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if EXCLUDED_DIRS.contains(&name.as_ref()) || name.starts_with('.') {
                continue;
            }
            collect(root, &path, files)?;
            continue;
        }
        if !is_snapshot_file(&name) {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .expect("inside root")
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        files.push((relative, std::fs::read(&path)?));
    }
    Ok(())
}

fn build_snapshot(problem_dir: &Path) -> Result<SourceSnapshot, String> {
    let mut files = Vec::new();
    collect(problem_dir, problem_dir, &mut files).map_err(|e| e.to_string())?;
    SourceSnapshot::from_files(files).map_err(|e| format!("invalid snapshot: {e}"))
}

/// Mirrors `analysis::load_spec`: re-derive the spec from the persisted
/// statement HTML + provenance sidecar.
fn load_spec(problem_dir: &Path) -> Result<ac_spec::ProblemSpec, String> {
    let analysis = problem_dir.join("analysis");
    let html = std::fs::read_to_string(analysis.join("statement.html"))
        .map_err(|e| format!("no statement.html: {e}"))?;
    let meta_text = std::fs::read_to_string(analysis.join("spec.meta.json"))
        .map_err(|e| format!("no spec.meta.json: {e}"))?;
    let meta: Value = serde_json::from_str(&meta_text).map_err(|e| e.to_string())?;
    let task = meta["task"].as_str().unwrap_or("").to_owned();
    let lang = meta["lang"].as_str().unwrap_or("ja").to_owned();
    let fetched = meta["fetched_at"].to_string();
    let (doc, limits) = ac_spec::parse_task_html(&task, &html, &fetched);
    Ok(ac_spec::extract_spec(&doc, &lang, &limits))
}

#[allow(clippy::too_many_lines)] // stage-by-stage pipeline mirrors the ac analyze source flow
pub fn run(problem_dir: &Path, task: &str, out_path: &Path) {
    let mut stages = serde_json::Map::new();
    let mut report = json!({ "task": task, "problem_dir": problem_dir });

    // Stage: spec load
    let t = Instant::now();
    let spec = match load_spec(problem_dir) {
        Ok(s) => {
            stages.insert("spec_ms".into(), json!(t.elapsed().as_millis()));
            s
        }
        Err(e) => {
            stages.insert("spec_ms".into(), json!(t.elapsed().as_millis()));
            report["error"] = json!({"stage": "spec", "message": e});
            write_out(out_path, &report, &stages);
            return;
        }
    };

    // Stage: snapshot
    let t = Instant::now();
    let snapshot = match build_snapshot(problem_dir) {
        Ok(s) => {
            stages.insert("snapshot_ms".into(), json!(t.elapsed().as_millis()));
            s
        }
        Err(e) => {
            stages.insert("snapshot_ms".into(), json!(t.elapsed().as_millis()));
            report["error"] = json!({"stage": "snapshot", "message": e});
            write_out(out_path, &report, &stages);
            return;
        }
    };
    let files = snapshot.len();
    let digest = snapshot.digest();
    let (kind, _entry) = match snapshot.kind(None) {
        Ok(k) => {
            let e = match &k {
                SnapshotKind::SingleFile { root, .. } => Some(root.clone()),
                SnapshotKind::CargoProject => None,
            };
            (k.to_string(), e)
        }
        Err(e) => (format!("unknown:{e}"), None),
    };
    report["extraction_kind"] = json!(kind);
    report["snapshot_files"] = json!(files);
    report["snapshot_digest"] = json!(digest);

    // Stage: charon extraction + lowering (Extractor does both)
    let t = Instant::now();
    let extractor = Extractor::default_extractor();
    let request = ExtractionRequest::new(snapshot);
    let outcome = extractor.extract_program(&request);
    stages.insert("extract_ms".into(), json!(t.elapsed().as_millis()));
    let outcome = match outcome {
        Ok(o) => o,
        Err(e) => {
            report["error"] = json!({"stage": "extract", "message": e.to_string()});
            write_out(out_path, &report, &stages);
            return;
        }
    };
    let artifact = &outcome.artifact;
    let stats = &outcome.lowering.stats;
    report["extraction"] = json!({
        "charon_version": artifact.charon_version,
        "toolchain_version": artifact.toolchain_version,
        "from_cache": artifact.from_cache,
        "charon_elapsed_ms": u64::try_from(artifact.elapsed.as_millis()).unwrap_or(u64::MAX),
        "functions_lowered": stats.functions_lowered,
        "functions_opaque_body": stats.functions_opaque_body,
        "opaque_instructions": stats.opaque_instructions,
        "lowering_diagnostics": outcome.lowering.diagnostics.iter().map(|d| format!("{:?}: {}", d.function_name.as_deref().unwrap_or("<unknown>"), d.message)).collect::<Vec<_>>(),
    });
    let program = outcome.program().clone();

    // AC_DUMP_EXTERNALS=1: inventory every external/unmodeled call site
    // and run it through the same classifier chain as ac-resource exec,
    // reporting which stage claims it (or FALLBACK = poisons the bound).
    if std::env::var("AC_DUMP_EXTERNALS").is_ok() {
        dump_externals(&program);
    }

    if std::env::var("AC_DUMP_OPS").is_ok() {
        fn scan_block(block: &ac_frontend::Block, fname: &str, out: &mut Vec<String>) {
            for instr in &block.instrs {
                match &instr.kind {
                    ac_frontend::InstrKind::Opaque { op } => {
                        let tgt = op.call.as_ref().map(|c| format!("{:?}", c.target));
                        out.push(format!("{fname} OPAQUE {} call={tgt:?}", op.operation));
                    }
                    ac_frontend::InstrKind::Call { target, .. } => {
                        out.push(format!("{fname} CALL {target:?}"));
                    }
                    ac_frontend::InstrKind::If {
                        then_block,
                        else_block,
                        ..
                    } => {
                        scan_block(then_block, fname, out);
                        if let Some(b) = else_block {
                            scan_block(b, fname, out);
                        }
                    }
                    ac_frontend::InstrKind::Loop { body, .. } => scan_block(body, fname, out),
                    ac_frontend::InstrKind::Match { arms, .. } => {
                        for a in arms {
                            scan_block(&a.body, fname, out);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut lines = Vec::new();
        for f in &program.functions {
            scan_block(&f.body, &f.name, &mut lines);
        }
        lines.sort();
        lines.dedup();
        for l in &lines {
            eprintln!("{l}");
        }
    }

    if std::env::var("AC_DUMP_COLLECT").is_ok() {
        for f in &program.functions {
            fn scan(block: &ac_frontend::Block, fname: &str, f: &ac_frontend::Function) {
                for instr in &block.instrs {
                    if let ac_frontend::InstrKind::Opaque { op } = &instr.kind
                        && let Some(call) = &op.call
                        && let ac_frontend::CallTarget::External { path, .. } = &call.target
                        && (path.contains("collect") || path.contains("Iterator::map"))
                    {
                        let tys: Vec<String> = call
                            .args
                            .iter()
                            .map(|a| {
                                format!(
                                    "{:?}",
                                    f.values.get(a.0 as usize).map_or(
                                        &ac_frontend::Type::Opaque("missing".into()),
                                        |v| &v.ty
                                    )
                                )
                            })
                            .collect();
                        eprintln!("COLLECTCALL {fname} path={path}\n  arg_tys={tys:?}");
                    }
                    match &instr.kind {
                        ac_frontend::InstrKind::If {
                            then_block,
                            else_block,
                            ..
                        } => {
                            scan(then_block, fname, f);
                            if let Some(b) = else_block {
                                scan(b, fname, f);
                            }
                        }
                        ac_frontend::InstrKind::Loop { body, .. } => scan(body, fname, f),
                        ac_frontend::InstrKind::Match { arms, .. } => {
                            for a in arms {
                                scan(&a.body, fname, f);
                            }
                        }
                        _ => {}
                    }
                }
            }
            scan(&f.body, &f.name, f);
        }
        for f in &program.functions {
            eprintln!("FN {}", f.name);
            if std::env::var("AC_DUMP_FN").is_ok_and(|n| f.name.contains(&n)) {
                fn dump_all(block: &ac_frontend::Block, depth: usize) {
                    for instr in &block.instrs {
                        let pad = "  ".repeat(depth);
                        let produces = instr.produces.map_or_default(|p| format!("->{p:?}"));
                        eprintln!(
                            "{pad}INSTR{produces} {:?} span={:?}",
                            instr.kind, instr.span
                        );
                        match &instr.kind {
                            ac_frontend::InstrKind::If {
                                then_block,
                                else_block,
                                ..
                            } => {
                                dump_all(then_block, depth + 1);
                                if let Some(b) = else_block {
                                    dump_all(b, depth + 1);
                                }
                            }
                            ac_frontend::InstrKind::Loop { body, .. } => dump_all(body, depth + 1),
                            ac_frontend::InstrKind::Match { arms, .. } => {
                                for a in arms {
                                    dump_all(&a.body, depth + 1);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                dump_all(&f.body, 1);
            }
            if std::env::var("AC_DUMP_COLLECT").is_ok() {
                eprintln!(
                    "FN {} params={:?}",
                    f.name,
                    f.signature
                        .params
                        .iter()
                        .map(|p| {
                            format!(
                                "{:?}",
                                f.values
                                    .get(p.value.0 as usize)
                                    .map_or(&ac_frontend::Type::Opaque("?".into()), |v| &v.ty)
                            )
                        })
                        .collect::<Vec<_>>(),
                );
            }
            if f.name.contains("call_mut") || f.name.contains("call_once") {
                fn dump_block(block: &ac_frontend::Block, depth: usize) {
                    for instr in &block.instrs {
                        let pad = "  ".repeat(depth);
                        match &instr.kind {
                            ac_frontend::InstrKind::Call { target, .. } => {
                                eprintln!("{pad}CALL {target:?}");
                            }
                            ac_frontend::InstrKind::Opaque { op } => {
                                eprintln!(
                                    "{pad}OPAQUE {} call={:?}",
                                    op.operation,
                                    op.call.as_ref().map(|c| &c.target)
                                );
                            }
                            ac_frontend::InstrKind::Loop { body, .. } => {
                                eprintln!("{pad}LOOP");
                                dump_block(body, depth + 1);
                            }
                            ac_frontend::InstrKind::If {
                                then_block,
                                else_block,
                                ..
                            } => {
                                eprintln!("{pad}IF");
                                dump_block(then_block, depth + 1);
                                if let Some(b) = else_block {
                                    eprintln!("{pad}ELSE");
                                    dump_block(b, depth + 1);
                                }
                            }
                            other => {
                                eprintln!("{pad}{:?}", std::mem::discriminant(other));
                            }
                        }
                    }
                }
                dump_block(&f.body, 1);
            }
        }
    }

    // Stage: I/O interpretation (ac-binding)
    let t = Instant::now();
    let io_report = ac_binding::interpret_program(&program);
    stages.insert("interpret_ms".into(), json!(t.elapsed().as_millis()));
    report["io_summaries"] = json!(io_report.summaries);
    report["io_assumptions"] = json!(io_report.assumptions);
    write_out(out_path, &report, &stages);

    // Stage: spec binding
    let t = Instant::now();
    let binding = if let Some(trace) = io_report.entry_trace.as_ref() {
        Some(ac_binding::bind_trace(trace, &spec, &program.files))
    } else {
        None
    };
    stages.insert("bind_ms".into(), json!(t.elapsed().as_millis()));
    report["binding"] = match &binding {
        Some(b) => serde_json::to_value(b).unwrap_or(Value::Null),
        None => Value::Null,
    };
    if binding.is_none() {
        report["notes"] = json!(["no entry trace; binding skipped"]);
    }
    write_out(out_path, &report, &stages);

    // Stage: resource analysis — the stage that hangs on real input.
    // Write the pre-resource report first so an outer `timeout` kill
    // still leaves extraction/binding data on disk.
    report["resource_started"] = json!(true);
    write_out(out_path, &report, &stages);
    let t = Instant::now();
    let resource_result = if std::env::var("AC_RESOURCE_UNLIMITED").is_ok() {
        ac_resource::analyze_program_with_budget(&program, ac_resource::AnalysisBudget::unlimited())
    } else {
        ac_resource::analyze_program(&program)
    };
    match resource_result {
        Ok(results) => {
            stages.insert("resource_ms".into(), json!(t.elapsed().as_millis()));
            report["bounds_count"] = json!(results.len());
            let mut v = serde_json::to_value(&results).unwrap_or(Value::Null);
            shrink_bounds(&mut v);
            report["bounds"] = v;
        }
        Err(errors) => {
            stages.insert("resource_ms".into(), json!(t.elapsed().as_millis()));
            report["program_errors"] =
                json!(errors.iter().map(ToString::to_string).collect::<Vec<_>>());
            report["bounds"] = json!([]);
        }
    }

    write_out(out_path, &report, &stages);
}

/// Truncates giant symbolic expressions in the serialized bounds so
/// corpus reports stay small; preserves the analytic signals the
/// evaluation needs (`expr_len`, `expr_has_unknown`, numeric bounds).
fn shrink_bounds(v: &mut Value) {
    const MAX_EXPR: usize = 100_000;
    let Some(bounds) = v.as_array_mut() else {
        return;
    };
    for b in bounds {
        let Some(sym) = b
            .get_mut("value")
            .and_then(|v| v.get_mut("symbolic"))
            .and_then(|s| s.as_object_mut())
        else {
            continue;
        };
        for key in [
            "expression",
            "asymptotic_upper",
            "asymptotic_tight",
            "asymptotic_domain",
        ] {
            let Some(s) = sym.get_mut(key).and_then(|x| x.as_str()) else {
                continue;
            };
            let full = s.to_owned();
            if full.len() <= MAX_EXPR {
                continue;
            }
            if key == "expression" {
                sym.insert("expr_full_len".into(), json!(full.len()));
                sym.insert(
                    "expr_has_unknown".into(),
                    json!(
                        full.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                            .any(|w| w == "unknown")
                    ),
                );
            }
            let truncated: String = full.chars().take(MAX_EXPR).collect();
            sym.insert(
                key.into(),
                json!(format!(
                    "{truncated}…[truncated {} chars]",
                    full.len() - truncated.len()
                )),
            );
        }
    }
}

/// Walks every function's instructions; for each `Call`/`Opaque` with an
/// external (or dynamic/direct-opaque) target, replicates the
/// `exec_external_call`/`exec_opaque` classifier chain on a throwaway
/// state and prints `EXT <func> <kind> <path-or-op> -> <verdict>`.
fn dump_externals(program: &ac_frontend::Program) {
    use ac_frontend::{CallTarget, InstrKind};

    fn scan_block(
        block: &ac_frontend::Block,
        fname: &str,
        state: &mut ac_resource::AbsState,
        function: &ac_frontend::Function,
    ) {
        for instr in &block.instrs {
            match &instr.kind {
                InstrKind::Call { target, args } => match target {
                    CallTarget::External { path, library } => {
                        let verdict =
                            classify_site(state, function, path, args, instr, library.clone());
                        eprintln!("EXT {fname} call {path} -> {verdict}");
                    }
                    CallTarget::Dynamic => {
                        eprintln!("EXT {fname} call <dynamic> -> FALLBACK");
                    }
                    CallTarget::Direct { .. } => {}
                },
                InstrKind::Opaque { op } => {
                    if let Some(call) = &op.call {
                        match &call.target {
                            CallTarget::External { path, library } => {
                                let verdict = classify_site(
                                    state,
                                    function,
                                    path,
                                    &call.args,
                                    instr,
                                    library.clone(),
                                );
                                eprintln!(
                                    "EXT {fname} opaque:{} {path} -> {verdict}",
                                    op.operation
                                );
                            }
                            CallTarget::Dynamic => {
                                eprintln!(
                                    "EXT {fname} opaque:{} <dynamic> -> FALLBACK",
                                    op.operation
                                );
                            }
                            CallTarget::Direct { function: fid } => {
                                eprintln!(
                                    "EXT {fname} opaque:{} <direct fid={:?}> -> OPAQUE_CONTRACT",
                                    op.operation, fid
                                );
                            }
                        }
                    } else {
                        let v = ac_resource::library::classify_llbc_op(&op.operation);
                        eprintln!(
                            "EXT {fname} llbcop {} -> {}",
                            op.operation,
                            if v.is_some() {
                                "CHEAP"
                            } else {
                                "OPAQUE_CONTRACT"
                            }
                        );
                    }
                }
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    scan_block(then_block, fname, state, function);
                    if let Some(b) = else_block {
                        scan_block(b, fname, state, function);
                    }
                }
                InstrKind::Loop { body, .. } => scan_block(body, fname, state, function),
                InstrKind::Match { arms, .. } => {
                    for a in arms {
                        scan_block(&a.body, fname, state, function);
                    }
                }
                _ => {}
            }
        }
    }

    for f in &program.functions {
        eprintln!("FUNC {}", f.name);
    }
    for f in &program.functions {
        let mut state = ac_resource::AbsState::new(f);
        scan_block(&f.body, &f.name, &mut state, f);
    }
}

/// Mirrors the classifier chain in `exec_external_call` (exec.rs) using a
/// throwaway state. Returns a short verdict string.
fn classify_site(
    state: &mut ac_resource::AbsState,
    function: &ac_frontend::Function,
    path: &str,
    args: &[ac_frontend::ValueId],
    instr: &ac_frontend::Instr,
    _library: Option<ac_frontend::LibraryRef>,
) -> &'static str {
    use ac_resource::library;
    if let Some(sc) = library::classify(path) {
        return match sc {
            library::SimpleCall::Diverging => "DIVERGING",
            library::SimpleCall::MayAbort => "MAY_ABORT",
            library::SimpleCall::Pure => "PURE",
            library::SimpleCall::Cheap => "CHEAP",
            library::SimpleCall::Environment => "ENV",
        };
    }
    if library::recognize(path).is_some() {
        return "CONTAINER";
    }
    // iter_apply needs real instr/args; on a fresh state consuming
    // adapters return None (untracked receiver) — same as a real
    // untracked receiver.
    if library::iter_apply(state, function, path, args, instr).is_some() {
        return "ITER";
    }
    if library::index_apply(state, path, args) {
        return "INDEX";
    }
    if library::linear_apply(state, path, args) {
        return "LINEAR";
    }
    if library::is_callback_path(path) {
        return "CALLBACK";
    }
    "FALLBACK"
}

fn write_out(out_path: &Path, report: &Value, stages: &serde_json::Map<String, Value>) {
    let mut doc = report.clone();
    doc["stages"] = Value::Object(stages.clone());
    let text = serde_json::to_string_pretty(&doc).expect("serialize");
    std::fs::write(out_path, text).expect("write out");
}
