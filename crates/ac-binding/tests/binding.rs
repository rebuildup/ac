//! Contract tests for RA2-2 semantic binding: real Charon-lowered LLBC
//! fixtures covering the S0 std-API paths (bytes-token reader, lines +
//! split reader, bulk reads + stdout writes).

use ac_binding::{BindingStatus, ConsumeKind, TraceNode, bind_trace, interpret_program};
use ac_llbc_lowering::lower_str;
use ac_spec::ProblemSpec;

fn lower_fixture(name: &str) -> ac_frontend::Program {
    let path = format!("{}/tests/fixtures/{name}.llbc", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    lower_str(&text)
        .unwrap_or_else(|e| panic!("lower {name}: {e}"))
        .program
}

fn spec(json: serde_json::Value) -> ProblemSpec {
    serde_json::from_value(json).expect("spec parses")
}

fn scalar(id: &str, _display: &str) -> serde_json::Value {
    serde_json::json!({
        "kind": "scalar",
        "symbol": id,
        "encoding": "integer"
    })
}

#[test]
fn bytes_token_reader_binds_symbols() {
    let program = lower_fixture("bytes");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    // The token reader consumes via the bytes()->collect chain: exactly
    // one whitespace-token event per `read::<usize>` call site, inside a
    // `0..n` loop for the body reads.
    let consumes: Vec<_> = trace.consumes().collect();
    assert!(
        consumes
            .iter()
            .all(|(_, m)| matches!(m.kind, ConsumeKind::Token { .. })),
        "expected only token consumes, got {:?}",
        consumes.iter().map(|(_, m)| &m.kind).collect::<Vec<_>>()
    );
    // n + one token inside the loop body.
    assert!(
        consumes.len() >= 2,
        "expected >=2 consumes, got {}",
        consumes.len()
    );

    // At least one Repeat node with a resolved trip.
    let has_repeat = trace.nodes().any(|n| matches!(n, TraceNode::Repeat { .. }));
    assert!(has_repeat, "expected a Repeat node for `for _ in 0..n`");

    // println! produced a Write event.
    assert!(trace.writes().count() >= 1, "expected stdout write");

    // Bind against spec: N then N repetitions of X_i.
    let s = spec(serde_json::json!({
        "schema_version": "ac-spec/1",
        "problem": {"id": "bytes", "version": "test"},
        "language": "en",
        "symbols": [
            {"id": "N", "display": "N"},
            {"id": "X", "display": "X_i"},
            {"id": "I", "display": "i"}
        ],
        "input": {
            "kind": "sequence",
            "items": [
                scalar("N", "N"),
                {
                    "kind": "repeat",
                    "count": {"op": "var", "base": "N"},
                    "index": "I",
                    "body": scalar("X", "X_i")
                }
            ]
        }
    }));
    let files = program.files.clone();
    let binding = bind_trace(trace, &s, &files);

    let n_bindings: Vec<_> = binding
        .bindings
        .iter()
        .filter(|b| b.symbol == "N")
        .collect();
    assert_eq!(
        n_bindings.len(),
        1,
        "N should bind exactly once: {:?}",
        binding.bindings
    );

    let x_bindings: Vec<_> = binding
        .bindings
        .iter()
        .filter(|b| b.symbol == "X")
        .collect();
    assert_eq!(
        x_bindings.len(),
        1,
        "X should bind once (symbolic body): {:?}",
        binding.bindings
    );
    assert_eq!(x_bindings[0].index, vec!["I".to_owned()]);

    // Trip check: `0..n` where n is the N token -> Exact.
    assert!(
        binding
            .trip_checks
            .iter()
            .any(|t| t.relation == ac_binding::TripRelation::Exact),
        "expected an Exact trip check, got {:?}",
        binding.trip_checks
    );

    // Token-boundary assumption is recorded (bytes() chain predicates
    // are unverified).
    assert!(
        binding
            .assumptions
            .iter()
            .any(|a| a.id == "ac-binding/reader-token-boundary"),
        "expected token-boundary assumption"
    );

    // Status is at least Partial (mismatches like unverified trip may
    // exist depending on lowering details) — bindings must be present.
    assert!(
        matches!(
            binding.status,
            BindingStatus::Matched | BindingStatus::Partial
        ),
        "unexpected status {:?}: {:?}",
        binding.status,
        binding.mismatches
    );
}

#[test]
fn lines_split_reader_binds_per_line_tokens() {
    let program = lower_fixture("branch");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    let consumes: Vec<_> = trace.consumes().collect();
    // T line + per-iteration (line boundary + 2 tokens) + ... at least
    // the structure exists.
    assert!(
        consumes.len() >= 3,
        "expected >=3 consumes, got {}",
        consumes.len()
    );
    assert!(
        consumes
            .iter()
            .any(|(_, m)| matches!(m.kind, ConsumeKind::Line)),
        "expected line consumes from BufRead::lines"
    );
    assert!(
        consumes
            .iter()
            .any(|(_, m)| matches!(m.kind, ConsumeKind::Token { .. })),
        "expected token consumes from split_whitespace"
    );

    // Spec: T, then T repetitions of (A_i B_i).
    let s = spec(serde_json::json!({
        "schema_version": "ac-spec/1",
        "problem": {"id": "branch", "version": "test"},
        "language": "en",
        "symbols": [
            {"id": "T", "display": "T"},
            {"id": "A", "display": "A_i"},
            {"id": "B", "display": "B_i"},
            {"id": "I", "display": "i"}
        ],
        "input": {
            "kind": "sequence",
            "items": [
                scalar("T", "T"),
                {
                    "kind": "repeat",
                    "count": {"op": "var", "base": "T"},
                    "index": "I",
                    "body": {
                        "kind": "sequence",
                        "items": [scalar("A", "A_i"), scalar("B", "B_i")]
                    }
                }
            ]
        }
    }));
    let files = program.files.clone();
    let binding = bind_trace(trace, &s, &files);

    assert!(
        binding.bindings.iter().any(|b| b.symbol == "T"),
        "T should bind: {:?}",
        binding.bindings
    );
    for sym in ["A", "B"] {
        let bs: Vec<_> = binding
            .bindings
            .iter()
            .filter(|b| b.symbol == sym)
            .collect();
        assert_eq!(
            bs.len(),
            1,
            "{sym} should bind once symbolically: {:?}",
            binding.bindings
        );
        assert_eq!(bs[0].index, vec!["I".to_owned()]);
    }
}

#[test]
fn bulk_read_produces_bulk_node_and_no_logical_consume() {
    let program = lower_fixture("paths");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    assert!(
        trace
            .nodes()
            .any(|n| matches!(n, TraceNode::BulkRead { .. })),
        "expected BulkRead node for read_to_string/read_to_end"
    );
    // read_line produces a Line consume.
    assert!(
        trace
            .consumes()
            .any(|(_, m)| matches!(m.kind, ConsumeKind::Line)),
        "expected a Line consume for read_line"
    );
    // stdout writes present (write!/flush path).
    assert!(trace.writes().count() >= 1, "expected stdout writes");
}

#[test]
fn function_summaries_cover_readers_and_writers() {
    let program = lower_fixture("bytes");
    let report = interpret_program(&program);
    assert!(
        report
            .summaries
            .iter()
            .any(|s| { !s.input_contracts.is_empty() || !s.output_contracts.is_empty() }),
        "expected at least one function summary with contracts: {:?}",
        report
            .summaries
            .iter()
            .map(|s| &s.function)
            .collect::<Vec<_>>()
    );
    // The `read` function should show the collect/parse contracts.
    assert!(
        report
            .summaries
            .iter()
            .any(|s| s.function.contains("read") && s.input_contracts.contains_key("iter.collect")),
        "read summary should record iter.collect: {:?}",
        report.summaries
    );
}
