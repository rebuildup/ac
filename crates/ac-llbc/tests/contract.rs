//! Contract tests: real Charon 0.1.331 `.llbc` fixtures must deserialize,
//! expose the structured body tree, files table, spans, item metadata,
//! generics and error flags, and tolerate (but preserve) schema drift.

use std::collections::BTreeSet;
use std::path::Path;

use ac_llbc::{Body, Dedup, Llbc, StatementKind};

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn parse(name: &str) -> Llbc {
    Llbc::from_json_str(&fixture(name)).expect("fixture must deserialize")
}

/// All [`ac_llbc::Block`]s nested inside a known statement kind: loop
/// bodies, switch branches, and unwind/cleanup handlers.
fn nested_blocks(kind: &ac_llbc::KnownStatementKind) -> Vec<&ac_llbc::Block> {
    use ac_llbc::KnownStatementKind as K;
    match kind {
        K::Loop(body) => vec![body],
        K::Switch { branches, .. } => branches.iter().collect(),
        K::Drop { on_unwind, .. }
        | K::DropEmptyBox { on_unwind, .. }
        | K::Assert { on_unwind, .. }
        | K::Call { on_unwind, .. }
        | K::Panic { on_unwind, .. } => vec![on_unwind],
        K::InlineAsm {
            fallthrough,
            labels,
            on_unwind,
            ..
        } => fallthrough
            .iter()
            .chain(labels.iter())
            .chain(std::iter::once(on_unwind))
            .collect(),
        _ => vec![],
    }
}

/// Assert every statement span in `block` (and nested blocks) resolves
/// into the files table, counting inline `Value` spans and `Deduplicated`
/// back-references.
fn check_block_spans(
    block: &ac_llbc::Block,
    file_count: u64,
    span_values: &mut usize,
    dedup_refs: &mut usize,
) {
    for stmt in &block.statements {
        match &stmt.span {
            Dedup::Value(_, span) => {
                *span_values += 1;
                assert!(span.data.file_id < file_count);
            }
            Dedup::Deduplicated(_) => *dedup_refs += 1,
            Dedup::Untagged(span) => assert!(span.data.file_id < file_count),
        }
        if let StatementKind::Known(kind) = &stmt.kind {
            for inner in nested_blocks(kind) {
                check_block_spans(inner, file_count, span_values, dedup_refs);
            }
        }
    }
}

/// Collect every statement kind name reachable in all structured bodies.
fn statement_kinds(llbc: &Llbc) -> BTreeSet<String> {
    fn walk_block(
        block: &ac_llbc::Block,
        out: &mut BTreeSet<String>,
        nested: &mut Vec<ac_llbc::Block>,
    ) {
        for stmt in &block.statements {
            out.insert(stmt.kind.name().unwrap_or("<unnamed>").to_owned());
            if let StatementKind::Known(kind) = &stmt.kind {
                for inner in nested_blocks(kind) {
                    nested.push(inner.clone());
                }
            }
        }
    }

    let mut kinds = BTreeSet::new();
    let mut worklist: Vec<ac_llbc::Block> = Vec::new();
    for (_, fun) in llbc.translated.iter_fun_decls() {
        if let Body::Structured(body) = &fun.body {
            worklist.push(body.body.clone());
        }
    }
    while let Some(block) = worklist.pop() {
        walk_block(&block, &mut kinds, &mut worklist);
    }
    kinds
}

#[test]
fn min_fixture_deserializes() {
    let llbc = parse("min.llbc");
    assert_eq!(llbc.charon_version, "0.1.331");
    assert!(!llbc.has_errors);
    assert!(!llbc.any_item_has_errors());
    assert_eq!(llbc.translated.crate_name, "min");
    assert_eq!(llbc.translated.files.len(), 1);
    assert!(llbc.translated.fun_decls.iter().flatten().count() > 0);
}

#[test]
fn structured_bodies_and_spans_are_exposed() {
    for name in ["min.llbc", "arith.llbc", "generic.llbc", "ctrl.llbc"] {
        let llbc = parse(name);
        let file_count = llbc.translated.files.len() as u64;
        assert!(file_count > 0, "{name}: files table empty");

        let mut structured = 0usize;
        let mut span_values = 0usize;
        let mut dedup_refs = 0usize;
        for (_, fun) in llbc.translated.iter_fun_decls() {
            // Every item carries resolvable metadata.
            let span = match &fun.item_meta.span {
                Dedup::Untagged(span) | Dedup::Value(_, span) => span,
                Dedup::Deduplicated(_) => {
                    panic!("{name}: item_meta.span must carry an inline span")
                }
            };
            assert!(
                span.data.file_id < file_count,
                "{name}: span file_id {} out of files table",
                span.data.file_id
            );
            span_values += 1;

            if let Body::Structured(body) = &fun.body {
                structured += 1;
                assert!(
                    body.body
                        .statements
                        .iter()
                        .any(|s| { matches!(s.kind, StatementKind::Known(_)) })
                );
            }
        }
        assert!(structured > 0, "{name}: no structured bodies");

        // Statement spans must reference the files table and the dedup
        // table must contain both inline values and back-references.
        for (_, fun) in llbc.translated.iter_fun_decls() {
            if let Body::Structured(body) = &fun.body {
                check_block_spans(&body.body, file_count, &mut span_values, &mut dedup_refs);
            }
        }
        assert!(dedup_refs > 0, "{name}: dedup back-references absent");
        let _ = span_values;
    }
}

#[test]
fn arith_fixture_covers_control_flow_kinds() {
    let llbc = parse("arith.llbc");
    let kinds = statement_kinds(&llbc);
    for expected in [
        "Assign",
        "Call",
        "Loop",
        "Switch",
        "Break",
        "Continue",
        "Return",
        "StorageLive",
        "StorageDead",
    ] {
        assert!(
            kinds.contains(expected),
            "missing statement kind {expected}"
        );
    }
    assert!(kinds.contains("Assert") || kinds.contains("UndefinedBehavior"));
}

#[test]
fn type_table_and_generics_are_exposed() {
    let llbc = parse("generic.llbc");
    assert_ne!(llbc.translated.type_decls.len(), 0);
    let with_meta = llbc
        .translated
        .iter_type_decls()
        .filter(|(_, decl)| !decl.item_meta.name.0.is_empty())
        .count();
    assert!(with_meta > 0, "type decls must carry item_meta names");

    // The generic function must expose its type parameters.
    let generic_funs: Vec<_> = llbc
        .translated
        .iter_fun_decls()
        .filter(|(_, f)| !f.generics.types.is_empty() || !f.generics.trait_clauses.is_empty())
        .collect();
    assert!(
        !generic_funs.is_empty(),
        "generic.llbc must contain a function with generic params"
    );

    // Local types inside bodies must use the dedup wrapper.
    let mut saw_dedup_ty = false;
    for (_, fun) in llbc.translated.iter_fun_decls() {
        if let Body::Structured(body) = &fun.body {
            for local in &body.locals.locals {
                match &local.ty {
                    Dedup::Value(..) | Dedup::Deduplicated(_) | Dedup::Untagged(_) => {
                        saw_dedup_ty = true;
                    }
                }
            }
        }
    }
    assert!(saw_dedup_ty, "local types must use Dedup<Ty>");
}

#[test]
fn fun_sig_and_body_variants_deserialize() {
    let llbc = parse("min.llbc");
    let main = llbc
        .translated
        .iter_fun_decls()
        .find(|(_, f)| {
            f.item_meta
                .name
                .0
                .iter()
                .any(|e| e.to_string().contains("main"))
        })
        .expect("main function must exist");
    assert!(matches!(main.1.body, Body::Structured(_)));
    assert!(!main.1.signature.is_unsafe);
    assert!(main.1.signature.output.payload().is_some());
}

#[test]
fn has_errors_is_never_silently_dropped() {
    // Craft a document with has_errors=true and a failing item.
    let mut doc = serde_json::to_value(parse("min.llbc")).unwrap();
    doc["has_errors"] = serde_json::json!(true);
    let text = serde_json::to_string(&doc).unwrap();
    let llbc = Llbc::from_json_str(&text).unwrap();
    assert!(llbc.has_errors);

    // Per-item flag path.
    let mut doc = serde_json::to_value(parse("min.llbc")).unwrap();
    let idx = doc["translated"]["fun_decls"]
        .as_array()
        .unwrap()
        .iter()
        .position(|v| !v.is_null())
        .unwrap();
    doc["translated"]["fun_decls"][idx]["item_meta"]["has_errors"] = serde_json::json!(true);
    let llbc = Llbc::from_json_str(&serde_json::to_string(&doc).unwrap()).unwrap();
    assert!(!llbc.has_errors);
    assert!(llbc.any_item_has_errors());
}

#[test]
fn unknown_fields_and_kinds_are_tolerated() {
    // Extra keys at record level land in `extra`; unknown statement kinds
    // become StatementKind::Unknown instead of failing.
    let mut doc = serde_json::to_value(parse("min.llbc")).unwrap();
    doc["translated"]["fun_decls"][0]["future_field"] = serde_json::json!(42);
    doc["translated"]["fun_decls"][0]["item_meta"]["future_meta"] = serde_json::json!({"x": 1});
    let llbc = Llbc::from_json_str(&serde_json::to_string(&doc).unwrap()).unwrap();
    let fun = llbc.translated.fun_decls.iter().flatten().next().unwrap();
    assert_eq!(fun.extra.get("future_field"), Some(&serde_json::json!(42)));
    assert!(fun.item_meta.extra.contains_key("future_meta"));

    // A statement kind this crate does not know must round-trip as Unknown.
    let stmt = serde_json::json!({
        "span": {"Untagged": {"data": {"file_id": 0, "beg": {"line": 1, "col": 0}, "end": {"line": 1, "col": 1}}, "generated_from_span": null}},
        "id": 0,
        "kind": {"FutureKind": {"some": "payload"}},
        "comments_before": []
    });
    let stmt: ac_llbc::Statement = serde_json::from_value(stmt).unwrap();
    assert!(matches!(stmt.kind, StatementKind::Unknown(_)));
    assert_eq!(stmt.kind.name(), Some("FutureKind"));
    // Serialize back: the unknown payload is preserved verbatim.
    let round = serde_json::to_value(&stmt.kind).unwrap();
    assert_eq!(round["FutureKind"]["some"], "payload");
}

#[test]
fn malformed_json_is_a_clean_error() {
    let truncated = &fixture("min.llbc")[..fixture("min.llbc").len() / 2];
    assert!(Llbc::from_json_str(truncated).is_err());
    assert!(Llbc::from_json_str("{\"charon_version\":").is_err());
    assert!(Llbc::from_json_str("not json").is_err());
    // Valid JSON that is not an LLBC document.
    assert!(Llbc::from_json_str("{}").is_err());
    assert!(Llbc::from_json_str("[]").is_err());
    // Missing required nested fields must error, not panic.
    assert!(
        Llbc::from_json_str(
            r#"{"charon_version":"0.1.331","translated":{"crate_name":"x"},"has_errors":false}"#
        )
        .is_err()
    );
}

/// Builds `min.llbc` with an arbitrarily deep array payload injected as an
/// unknown `translated`-level key (lands in `TranslatedCrate::extra` as a
/// raw `serde_json::Value`, the same shape Charon uses for unmodeled
/// fields). Returns `(json_text, depth)`.
fn deeply_nested_doc(depth: usize) -> (String, usize) {
    let mut nested = serde_json::Value::Null;
    for _ in 0..depth {
        nested = serde_json::Value::Array(vec![nested]);
    }
    let mut doc = serde_json::to_value(parse("min.llbc")).unwrap();
    doc["translated"]["deeply_nested_future_field"] = nested;
    (serde_json::to_string(&doc).unwrap(), depth)
}

#[test]
fn deeply_nested_payload_beyond_recursion_limit_parses() {
    // RA2-5 corpus evaluation regression (issue #202, abc483_e): real
    // Charon output nests deeper than serde_json's 128-level recursion
    // cap — the failing document reached depth 138. ac-llbc lifts the cap
    // and grows the stack on demand; plain serde_json must still reject
    // the same text, proving the relaxation lives in our entry points.
    let (text, depth) = deeply_nested_doc(300);
    assert!(serde_json::from_str::<serde_json::Value>(&text).is_err());

    let llbc = Llbc::from_json_str(&text).expect("deep nesting must parse");
    let stored = &llbc.translated.extra["deeply_nested_future_field"];
    // The payload survived verbatim: `depth` nested arrays around null.
    let mut cursor = stored;
    for _ in 0..depth {
        cursor = &cursor.as_array().unwrap()[0];
    }
    assert_eq!(cursor, &serde_json::Value::Null);

    // The bytes entry point shares the same handling.
    Llbc::from_json_slice(text.as_bytes()).expect("deep nesting must parse");

    // The raw `Value` view used by ac-llbc-lowering tolerates it too.
    let raw = ac_llbc::value_from_json_str(&text).expect("raw value must parse");
    assert!(raw["translated"]["deeply_nested_future_field"].is_array());
}
