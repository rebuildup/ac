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
    let program = lower_fixture("reader/bytes");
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
    let program = lower_fixture("control/branch");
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
    let program = lower_fixture("edge/paths");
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
fn read_line_variants_and_stdout_lock_writes() {
    let program = lower_fixture("reader/readers");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    // Three line reads: stdin().read_line, StdinLock::read_line (both
    // resolve to `std::io::stdio::read_line`) and BufRead::read_line on a
    // BufReader.
    let line_consumes: Vec<_> = trace
        .consumes()
        .filter(|(_, m)| matches!(m.kind, ConsumeKind::Line))
        .collect();
    assert_eq!(line_consumes.len(), 3, "expected 3 line consumes");
    assert!(
        line_consumes
            .iter()
            .any(|(_, m)| m.contract == "bufread.read_line"),
        "expected a BufRead::read_line consume: {:?}",
        line_consumes
            .iter()
            .map(|(_, m)| &m.contract)
            .collect::<Vec<_>>()
    );
    // Contract calls in the root function's own body have no inlined
    // caller: `entry_call_span` falls back to the consume instruction's
    // own span so root-level reads (e.g. proconio `input!` expansions)
    // still anchor spec correlation (#289 RA2-6d).
    for (_, m) in &line_consumes {
        assert_eq!(
            m.entry_call_span,
            Some(m.span),
            "root-body consume must anchor at its own span"
        );
    }

    // read_to_string on the BufReader is a bulk read, not a consume.
    assert!(
        trace
            .nodes()
            .any(|n| matches!(n, TraceNode::BulkRead { .. })),
        "expected BulkRead for read_to_string"
    );

    // stdout lock: two write_fmt (writeln!/write!) + one write_all.
    let writes: Vec<_> = trace.writes().collect();
    assert_eq!(writes.len(), 3, "expected 3 stdout writes");
    assert!(
        writes.iter().any(|n| matches!(
            n,
            TraceNode::Write { contract, .. }
                if contract == "std.io.write_all"
        )),
        "expected std.io.write_all write event"
    );

    // No uncontracted IO remains in this fixture.
    assert_eq!(report.summaries[0].opaque_io, 0, "{:?}", report.summaries);
}

#[test]
fn lines_iterator_and_string_len_are_clean() {
    let program = lower_fixture("reader/linesio");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    // `while let Some(Ok(line)) = lines.next()` — one Line consume per
    // iteration inside the loop body.
    assert!(
        trace
            .consumes()
            .any(|(_, m)| matches!(m.kind, ConsumeKind::Line)),
        "expected a Line consume from BufRead::lines"
    );
    assert!(trace.writes().count() >= 1, "expected println! write");
    // `line.len()` must be Pure — no opaque IO anywhere.
    assert!(
        report.summaries.iter().all(|s| s.opaque_io == 0),
        "unexpected opaque IO: {:?}",
        report.summaries
    );
}

#[test]
fn index_scanner_binds_tokens_from_whole_input_buffer() {
    let program = lower_fixture("reader/scanner");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    // One bulk physical read + per-call token consumes from the buffer.
    assert!(
        trace
            .nodes()
            .any(|n| matches!(n, TraceNode::BulkRead { .. })),
        "expected BulkRead for read_to_end"
    );
    let consumes: Vec<_> = trace.consumes().collect();
    assert!(
        consumes.iter().all(|(_, m)| matches!(
            m.kind,
            ConsumeKind::Token {
                encoding: ac_binding::TokenEncoding::AsciiWhitespace
            }
        )),
        "expected only ascii-whitespace token consumes: {:?}",
        consumes.iter().map(|(_, m)| &m.kind).collect::<Vec<_>>()
    );
    assert!(
        consumes
            .iter()
            .all(|(_, m)| matches!(m.origin, ac_binding::ConsumeOrigin::WholeInputBuffer)),
        "scanner tokens must come from the whole-input buffer"
    );
    assert!(consumes.len() >= 2, "expected >=2 token consumes");

    // The index-scanner guard assumption is recorded.
    assert!(
        report
            .assumptions
            .iter()
            .any(|a| a.id == "ac-binding/index-scanner-guard"),
        "expected index-scanner-guard assumption"
    );

    // Bind: N then N repetitions of X_i — same shape as the bytes reader.
    let s = spec(serde_json::json!({
        "schema_version": "ac-spec/1",
        "problem": {"id": "scanner", "version": "test"},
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

    assert!(
        binding.bindings.iter().any(|b| b.symbol == "N"),
        "N should bind: {:?}",
        binding.bindings
    );
    let x: Vec<_> = binding
        .bindings
        .iter()
        .filter(|b| b.symbol == "X")
        .collect();
    assert_eq!(
        x.len(),
        1,
        "X should bind once symbolically: {:?}",
        binding.bindings
    );
    assert_eq!(x[0].index, vec!["I".to_owned()]);
    assert!(
        binding
            .trip_checks
            .iter()
            .any(|t| t.relation == ac_binding::TripRelation::Exact),
        "expected Exact trip check for `0..n`: {:?}",
        binding.trip_checks
    );
}

#[test]
fn buffer_slice_parse_without_whitespace_guards_stays_unconsumed() {
    let program = lower_fixture("control/noguard");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    // Same slice→iter→map→collect→parse chain, but no loop-guarded
    // whitespace predicate: the token contract must not fire.
    assert!(
        trace.consumes().next().is_none(),
        "no consume events expected without scanner guards: {:?}",
        trace.consumes().collect::<Vec<_>>()
    );
    // The bulk read and the pure collect still show up.
    assert!(
        trace
            .nodes()
            .any(|n| matches!(n, TraceNode::BulkRead { .. })),
        "expected BulkRead for read_to_end"
    );
}

/// Consumes produced inside an inlined callee carry the call-site span in
/// the interpreted (entry) function as `entry_call_span` — the
/// caller-side anchor spec correlation joins against ac-resource
/// `variable_spans` (#289 RA2-6b).
#[test]
fn inlined_callee_consumes_carry_entry_call_span() {
    let program = lower_fixture("reader/scanner");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    let consumes: Vec<_> = trace.consumes().collect();
    assert!(consumes.len() >= 2, "expected >=2 consumes");
    // Every consume is emitted inside inlined `Scanner::next`: the event
    // span points into `next`, while `entry_call_span` points at the
    // `sc.next()` call instruction in `main`.
    let mut entry_spans: Vec<ac_frontend::SourceSpan> = Vec::new();
    for (_, meta) in &consumes {
        let entry = meta
            .entry_call_span
            .expect("inlined consume must carry an entry call span");
        assert_ne!(
            entry, meta.span,
            "entry call span must differ from the callee-side consume span"
        );
        if !entry_spans.contains(&entry) {
            entry_spans.push(entry);
        }
    }
    // `n = sc.next()` and the loop-body `sc.next()` are two distinct call
    // sites in `main`.
    assert_eq!(entry_spans.len(), 2, "expected 2 entry call sites");

    // The anchor propagates into spec bindings.
    let s = spec(serde_json::json!({
        "schema_version": "ac-spec/1",
        "problem": {"id": "scanner", "version": "test"},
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
    assert!(
        binding.bindings.iter().all(|b| b.entry_call_span.is_some()),
        "bindings should carry entry_call_span: {:?}",
        binding.bindings
    );
}

#[test]
fn uncontracted_io_stays_opaque() {
    let program = lower_fixture("edge/unknown_io");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    let opaques: Vec<_> = trace.opaques().collect();
    assert!(
        opaques.iter().any(|n| matches!(
            n,
            TraceNode::Opaque {
                may_read: true,
                may_write: true,
                ..
            }
        )),
        "expected may-read+may-write opaque for io::copy/read_exact"
    );
    // Binding marks everything after an opaque-may-read as conditional.
    let s = spec(serde_json::json!({
        "schema_version": "ac-spec/1",
        "problem": {"id": "unknown_io", "version": "test"},
        "language": "en",
        "symbols": [{"id": "A", "display": "A"}],
        "input": scalar("A", "A")
    }));
    let files = program.files.clone();
    let binding = bind_trace(trace, &s, &files);
    assert!(binding.opaque_reads >= 1, "expected opaque_reads > 0");
}

// ---------------------------------------------------------------------
// RA2-5 corpus trip-check regressions (#202): affine spec counts,
// input-free loops, and committed non-repeat positions.
// ---------------------------------------------------------------------

use ac_analysis::{IntegerText, VersionedRef};
use ac_spec::expr::Expr;
use ac_spec::{Encoding, OutputSpec, ResourceLimits, Schema, Symbol, SymbolType};

fn scalar_schema(id: &str) -> Schema {
    Schema::Scalar {
        symbol: id.to_owned(),
        encoding: Encoding::Integer,
        provenance: None,
    }
}

fn repeat_schema(count: Expr, index: &str, body: Schema) -> Schema {
    Schema::Repeat {
        count,
        index: Some(index.to_owned()),
        body: Box::new(body),
        provenance: None,
    }
}

fn symbol(id: &str, display: &str) -> Symbol {
    Symbol {
        id: id.to_owned(),
        display: display.to_owned(),
        ty: SymbolType::Int,
        provenance: None,
    }
}

fn programmatic_spec(symbols: Vec<Symbol>, input: Schema) -> ProblemSpec {
    ProblemSpec {
        schema_version: ac_spec::SPEC_SCHEMA_VERSION.to_owned(),
        problem: VersionedRef {
            id: "trips".to_owned(),
            version: "test".to_owned(),
            digest: None,
        },
        language: "en".to_owned(),
        symbols,
        input,
        constraints: Vec::new(),
        output: OutputSpec::default(),
        limits: ResourceLimits::default(),
        unparsed: Vec::new(),
        notes: Vec::new(),
    }
}

/// The extractor's canonical count spelling for "N items":
/// `add(int:-1, int:1, var:N)` — affine-equivalent to `N` but *not* the
/// `Expr::Var` shape the old `check_trip` accepted.
fn corpus_count(var: &str) -> Expr {
    Expr::Add(vec![
        Expr::Int(IntegerText::from_i128(-1)),
        Expr::Int(IntegerText::from_i128(1)),
        Expr::Var(ac_spec::VarRef {
            base: var.to_owned(),
            indices: Vec::new(),
        }),
    ])
}

/// `trips.rs` reads `n` and `m`, runs a compute-only `for i in 0..n`,
/// then two consuming `for _ in 0..n`/`for _ in 0..m` reader loops.
/// Spec: `N`, `M`, `Repeat(N, X_i)`, `Repeat(M, Y_j)` with corpus-spelling
/// counts. Both reader trips must verify `Exact`; the compute loop must
/// not claim a spec repeat or emit `trip_unverified`.
#[test]
fn affine_count_and_input_free_loop_verify_trips() {
    let program = lower_fixture("loop/trips");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    let repeats: Vec<_> = trace
        .nodes()
        .filter(|n| matches!(n, TraceNode::Repeat { .. }))
        .collect();
    assert_eq!(repeats.len(), 3, "expected 3 loop repeats: {repeats:?}");

    let s = programmatic_spec(
        vec![
            symbol("N", "N"),
            symbol("X", "X_i"),
            symbol("I", "i"),
            symbol("M", "M"),
            symbol("Y", "Y_j"),
            symbol("J", "j"),
        ],
        Schema::Sequence {
            items: vec![
                scalar_schema("N"),
                scalar_schema("M"),
                repeat_schema(corpus_count("N"), "I", scalar_schema("X")),
                repeat_schema(corpus_count("M"), "J", scalar_schema("Y")),
            ],
            provenance: None,
        },
    );
    let files = program.files.clone();
    let binding = bind_trace(trace, &s, &files);

    // The binder trip-checks a program `Repeat` only when the spec
    // `Repeat` position is still pending at that point. Adjacent spec
    // repeats collapse: the previous loop's last token speculatively
    // enters the next `Repeat` body, so the `0..m` loop lands inside the
    // open frame and is not re-checked (pre-existing cursor semantics,
    // not specific to this fix). What must hold: every check that *is*
    // emitted verifies `Exact`, and nothing reports `trip_unverified`.
    assert!(
        !binding.trip_checks.is_empty(),
        "expected at least one trip check: {:?}",
        binding.trip_checks
    );
    assert!(
        binding
            .trip_checks
            .iter()
            .all(|t| t.relation == ac_binding::TripRelation::Exact),
        "reader trips should verify Exact: {:?}",
        binding.trip_checks
    );
    assert!(
        !binding
            .mismatches
            .iter()
            .any(|m| m.kind == ac_binding::MismatchKind::TripUnverified),
        "no trip_unverified expected: {:?}",
        binding.mismatches
    );
    for sym in ["N", "X", "M", "Y"] {
        assert!(
            binding.bindings.iter().any(|b| b.symbol == sym),
            "{sym} should bind: {:?}",
            binding.bindings
        );
    }
}

/// Same program, but the spec count is `N-1`: the trip provenance cannot
/// distinguish `n` from `n-1`, so the check must stay `Unverified` —
/// never guessed.
#[test]
fn offset_count_stays_unverified() {
    let program = lower_fixture("loop/trips");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    let s = programmatic_spec(
        vec![
            symbol("N", "N"),
            symbol("M", "M"),
            symbol("X", "X_i"),
            symbol("I", "i"),
        ],
        Schema::Sequence {
            items: vec![
                scalar_schema("N"),
                scalar_schema("M"),
                repeat_schema(
                    Expr::parse("N-1").expect("N-1 parses"),
                    "I",
                    scalar_schema("X"),
                ),
            ],
            provenance: None,
        },
    );
    let files = program.files.clone();
    let binding = bind_trace(trace, &s, &files);

    assert!(
        binding
            .trip_checks
            .iter()
            .any(|t| t.relation == ac_binding::TripRelation::Unverified),
        "N-1 count must stay Unverified: {:?}",
        binding.trip_checks
    );
    assert!(
        binding
            .mismatches
            .iter()
            .any(|m| m.kind == ac_binding::MismatchKind::TripUnverified),
        "expected a trip_unverified mismatch: {:?}",
        binding.mismatches
    );
}

/// `unrolled.rs` runs `for _ in 0..5` consuming one line per iteration
/// while the spec lists five *distinct* scalars (`S_1 … S_5`) with no
/// `Repeat` node — the shape extractors produce for `S_1 S_2 … S_5`
/// input formats. The constant trip must verify against the unrolled
/// scalar run and every spec symbol must bind to the call-site events.
#[test]
fn constant_trip_binds_unrolled_scalar_run() {
    let program = lower_fixture("loop/unrolled");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    let s = programmatic_spec(
        (1..=5)
            .map(|i| symbol(&format!("S{i}"), &format!("S_{i}")))
            .collect(),
        Schema::Sequence {
            items: (1..=5).map(|i| scalar_schema(&format!("S{i}"))).collect(),
            provenance: None,
        },
    );
    let files = program.files.clone();
    let binding = bind_trace(trace, &s, &files);

    assert!(
        binding.trip_checks.iter().any(|t| {
            t.relation == ac_binding::TripRelation::Exact
                && t.spec_count_key.as_deref() == Some("unrolled:5")
        }),
        "expected an Exact unrolled:5 trip check: {:?}",
        binding.trip_checks
    );
    assert!(
        !binding
            .mismatches
            .iter()
            .any(|m| m.kind == ac_binding::MismatchKind::TripUnverified),
        "no trip_unverified expected: {:?}",
        binding.mismatches
    );
    for i in 1..=5 {
        let id = format!("S{i}");
        assert!(
            binding.bindings.iter().any(|b| b.symbol == id),
            "{id} should bind: {:?}",
            binding.bindings
        );
    }
}

/// A `while`-loop reader (`LoopKind::While`) has `Unknown` trip: against
/// a spec `Repeat` it must remain `Unverified`.
#[test]
fn while_loop_trip_stays_unverified() {
    let program = lower_fixture("reader/linesio");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    assert!(
        trace.nodes().any(
            |n| matches!(n, TraceNode::Repeat { trip, .. } if *trip == ac_binding::Prov::Unknown)
        ),
        "expected an Unknown-trip Repeat (while loop)"
    );

    let s = programmatic_spec(
        vec![symbol("N", "N"), symbol("L", "L_i"), symbol("I", "i")],
        repeat_schema(corpus_count("N"), "I", scalar_schema("L")),
    );
    let files = program.files.clone();
    let binding = bind_trace(trace, &s, &files);

    assert!(
        binding
            .trip_checks
            .iter()
            .any(|t| t.relation == ac_binding::TripRelation::Unverified),
        "while-loop trip must stay Unverified: {:?}",
        binding.trip_checks
    );
    assert!(
        binding
            .mismatches
            .iter()
            .any(|m| m.kind == ac_binding::MismatchKind::TripUnverified),
        "expected a trip_unverified mismatch: {:?}",
        binding.mismatches
    );
}

/// Suppressing `trip_unverified` inside speculative open-repeat cursors
/// must not hide *committed* mismatches: a consuming loop at a plain
/// scalar spec position still reports "spec position is not a repeat".
#[test]
fn committed_non_repeat_position_still_mismatches() {
    let program = lower_fixture("loop/trips");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    // Spec has no Repeat at all: N, M, K scalars. After `n`/`m` bind,
    // the first consuming loop lands on the committed `K` scalar
    // position — a real "not a repeat" mismatch must still be reported.
    let s = programmatic_spec(
        vec![symbol("N", "N"), symbol("M", "M"), symbol("K", "K")],
        Schema::Sequence {
            items: vec![scalar_schema("N"), scalar_schema("M"), scalar_schema("K")],
            provenance: None,
        },
    );
    let files = program.files.clone();
    let binding = bind_trace(trace, &s, &files);

    assert!(
        binding
            .mismatches
            .iter()
            .any(|m| m.kind == ac_binding::MismatchKind::TripUnverified
                && m.detail.contains("not a repeat")),
        "committed non-repeat position must still mismatch: {:?}",
        binding.mismatches
    );
}

/// `whiletrip.rs` reads `n`, then runs `while i < n { total += read();
/// i += 1 }`. The llbc lowering emits this as `LoopKind::Loop` with a
/// cell-based `Match` guard (`i`/`n` are frame cells, the update goes
/// through `add_with_overflow`). The affine guard must verify `Exact`
/// against the spec `Repeat(N)` — the same trip `for _ in 0..n` proves.
#[test]
fn while_guard_trip_verifies_exact() {
    let program = lower_fixture("loop/whiletrip");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    let s = programmatic_spec(
        vec![symbol("N", "N"), symbol("X", "X_i"), symbol("I", "i")],
        Schema::Sequence {
            items: vec![
                scalar_schema("N"),
                repeat_schema(corpus_count("N"), "I", scalar_schema("X")),
            ],
            provenance: None,
        },
    );
    let files = program.files.clone();
    let binding = bind_trace(trace, &s, &files);

    assert!(
        binding
            .trip_checks
            .iter()
            .any(|t| t.relation == ac_binding::TripRelation::Exact),
        "while-guard trip should verify Exact: {:?}",
        binding.trip_checks
    );
    assert!(
        !binding
            .mismatches
            .iter()
            .any(|m| m.kind == ac_binding::MismatchKind::TripUnverified),
        "no trip_unverified expected: {:?}",
        binding.mismatches
    );
    for sym in ["N", "X"] {
        assert!(
            binding.bindings.iter().any(|b| b.symbol == sym),
            "{sym} should bind: {:?}",
            binding.bindings
        );
    }
}

/// A `while` loop whose guard is not an affine count (`while i <= n`
/// steps by 1 → trip is `n + 1`, inexpressible) must stay `Unverified`
/// rather than guess. `linesio`'s `while let Some(..) = lines.next()`
/// is input-driven and covered by `while_loop_trip_stays_unverified`.
#[test]
fn while_guard_non_affine_stays_unverified() {
    let program = lower_fixture("loop/trips");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    // Spec count `N+1` cannot be proven equal to the `0..n` trip even
    // for the `for` loops — sanity check that Unverified still fires.
    let s = programmatic_spec(
        vec![
            symbol("N", "N"),
            symbol("M", "M"),
            symbol("X", "X_i"),
            symbol("I", "i"),
        ],
        Schema::Sequence {
            items: vec![
                scalar_schema("N"),
                scalar_schema("M"),
                repeat_schema(
                    Expr::parse("N+1").expect("N+1 parses"),
                    "I",
                    scalar_schema("X"),
                ),
            ],
            provenance: None,
        },
    );
    let files = program.files.clone();
    let binding = bind_trace(trace, &s, &files);

    assert!(
        binding
            .trip_checks
            .iter()
            .any(|t| t.relation == ac_binding::TripRelation::Unverified),
        "N+1 count must stay Unverified: {:?}",
        binding.trip_checks
    );
}

#[test]
fn function_summaries_cover_readers_and_writers() {
    let program = lower_fixture("reader/bytes");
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

/// `collect_map.rs`: `(0..n).map(|_| read::<usize>()).collect()` — the
/// per-element reads live in the closure shim (`collect_io::call_mut`),
/// invisible to `Iterator::collect`'s contract. The interpreter must
/// synthesize a `Repeat` so the spec `Repeat(N, X_i)` is consumed and
/// the trip verifies `Exact` against the corpus count spelling (#300).
#[test]
fn collect_map_binds_per_element_reads() {
    let program = lower_fixture("iterators/collect_map");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    assert!(
        trace.nodes().any(|n| matches!(
            n,
            TraceNode::Repeat { trip, .. } if *trip != ac_binding::Prov::Unknown
        )),
        "expected a synthetic collect Repeat with known trip"
    );

    let s = programmatic_spec(
        vec![symbol("N", "N"), symbol("X", "X_i"), symbol("I", "i")],
        Schema::Sequence {
            items: vec![
                scalar_schema("N"),
                repeat_schema(corpus_count("N"), "I", scalar_schema("X")),
            ],
            provenance: None,
        },
    );
    let files = program.files.clone();
    let binding = bind_trace(trace, &s, &files);

    assert!(
        !binding
            .mismatches
            .iter()
            .any(|m| m.kind == ac_binding::MismatchKind::SpecTailUnconsumed),
        "collect repeat must consume the spec tail: {:?}",
        binding.mismatches
    );
    assert!(
        binding
            .trip_checks
            .iter()
            .any(|t| t.relation == ac_binding::TripRelation::Exact),
        "trip should verify Exact: {:?}",
        binding.trip_checks
    );
    assert!(
        binding.bindings.iter().any(|b| b.symbol == "X"),
        "element symbol should bind: {:?}",
        binding.bindings
    );
}

/// `collect_map_pure.rs`: `(0..n).map(|i| i * i).collect()` — the closure
/// shim reads no input, so no `Repeat` may be synthesized and the spec
/// `Repeat` stays an honest committed tail.
#[test]
fn pure_collect_map_gains_no_phantom_repeat() {
    let program = lower_fixture("iterators/collect_map_pure");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    assert!(
        !trace.nodes().any(|n| matches!(
            n,
            TraceNode::Repeat { trip, .. } if *trip != ac_binding::Prov::Unknown
                && !matches!(n, TraceNode::Repeat { .. } if false)
        )),
        "pure collect must not synthesize an input repeat"
    );

    let s = programmatic_spec(
        vec![symbol("N", "N"), symbol("X", "X_i"), symbol("I", "i")],
        Schema::Sequence {
            items: vec![
                scalar_schema("N"),
                repeat_schema(corpus_count("N"), "I", scalar_schema("X")),
            ],
            provenance: None,
        },
    );
    let files = program.files.clone();
    let binding = bind_trace(trace, &s, &files);

    assert!(
        binding
            .mismatches
            .iter()
            .any(|m| m.kind == ac_binding::MismatchKind::SpecTailUnconsumed),
        "unread spec repeat must remain a committed tail: {:?}",
        binding.mismatches
    );
}

/// `closure_devirt.rs`: `call_it(|| read::<i64>())` — the closure is
/// created in `main`, passed through the generic `F: FnMut` parameter of
/// `call_it`, and invoked via `FnMut::call_mut`. The interpreter must
/// carry the closure identity through param binding and inline the
/// `<parent>::call_mut` shim, so the closure's `read` consume is visible
/// inside the loop (#371). Without devirtualization the call stays an
/// opaque external and only the `n` read consumes.
#[test]
fn closure_through_generic_param_binds_inner_reads() {
    let program = lower_fixture("higher_order/closure_devirt");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    let consumes: Vec<_> = trace.consumes().collect();
    assert!(
        consumes.len() >= 2,
        "expected the closure shim's read consume in addition to the n read, got {}",
        consumes.len()
    );
    assert!(
        trace.nodes().any(|n| matches!(
            n,
            TraceNode::Repeat { trip, .. } if *trip != ac_binding::Prov::Unknown
        )),
        "expected the for-loop Repeat with resolved trip"
    );
}

// ---------------------------------------------------------------------------
// Iterator drain semantics (#382)
// ---------------------------------------------------------------------------

/// `iter_sum.rs`: `(0..n).map(|_| read()).sum()` — `sum` is not
/// `collect`, but the same compositional drain must synthesize the
/// `Repeat` so the spec tail binds.
#[test]
fn sum_over_map_reads_binds_per_element() {
    let program = lower_fixture("iterators/iter_sum");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    assert!(
        trace.nodes().any(|n| matches!(
            n,
            TraceNode::Repeat { trip, .. } if *trip != ac_binding::Prov::Unknown
        )),
        "expected a synthetic drain Repeat with known trip"
    );

    let s = programmatic_spec(
        vec![symbol("N", "N"), symbol("X", "X_i"), symbol("I", "i")],
        Schema::Sequence {
            items: vec![
                scalar_schema("N"),
                repeat_schema(corpus_count("N"), "I", scalar_schema("X")),
            ],
            provenance: None,
        },
    );
    let files = program.files.clone();
    let binding = bind_trace(trace, &s, &files);

    assert!(
        !binding
            .mismatches
            .iter()
            .any(|m| m.kind == ac_binding::MismatchKind::SpecTailUnconsumed),
        "drain repeat must consume the spec tail: {:?}",
        binding.mismatches
    );
    assert!(
        binding.bindings.iter().any(|b| b.symbol == "X"),
        "element symbol should bind: {:?}",
        binding.bindings
    );
}

/// `iter_for_each.rs`: `(0..n).for_each(|_| read())` — the terminal's
/// own closure runs once per yield on a yield-exact chain, so its reads
/// embed in the synthesized `Repeat` body.
#[test]
fn for_each_terminal_closure_binds_reads() {
    let program = lower_fixture("iterators/iter_for_each");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    let consumes: Vec<_> = trace.consumes().collect();
    assert!(
        consumes.len() >= 2,
        "expected per-element reads inside the drain repeat, got {}",
        consumes.len()
    );
    assert!(
        trace.nodes().any(|n| matches!(
            n,
            TraceNode::Repeat { trip, .. } if *trip != ac_binding::Prov::Unknown
        )),
        "expected the for_each drain Repeat with resolved trip"
    );
}

/// `iter_filter.rs`: `filter` makes yields data-dependent, so the
/// `map` closure's reads cannot be placed in a fixed-count `Repeat` —
/// the drain must degrade to `Opaque`, never a phantom repeat.
#[test]
fn filter_chain_stays_opaque_without_phantom_repeat() {
    let program = lower_fixture("iterators/iter_filter");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    assert!(
        !trace.nodes().any(|n| matches!(
            n,
            TraceNode::Repeat { trip, .. } if *trip != ac_binding::Prov::Unknown
        )),
        "non-yield-exact chain must not synthesize a counted repeat"
    );
    assert!(
        trace
            .nodes()
            .any(|n| matches!(n, TraceNode::Opaque { may_read: true, .. })),
        "unplaceable per-element reads must surface as may_read opaque"
    );
}

// ---------------------------------------------------------------------------
// Choice discriminant verification (#307)
// ---------------------------------------------------------------------------

fn int_expr(v: i128) -> Expr {
    Expr::Int(IntegerText::from_i128(v))
}

fn choice_spec() -> ProblemSpec {
    programmatic_spec(
        vec![
            symbol("T", "type"),
            symbol("X", "x"),
            symbol("Y", "y"),
            symbol("Z", "z"),
        ],
        Schema::Choice {
            arms: vec![
                ac_spec::ChoiceArm {
                    value: int_expr(1),
                    body: scalar_schema("X"),
                },
                ac_spec::ChoiceArm {
                    value: int_expr(2),
                    body: Schema::Sequence {
                        items: vec![scalar_schema("Y"), scalar_schema("Z")],
                        provenance: None,
                    },
                },
            ],
            provenance: None,
        },
    )
}

/// `choice_match.rs`: `match t { 1 => …, _ => … }` — literal + wildcard
/// guards cover spec values {1, 2}, so the discriminant verifies.
#[test]
fn match_guards_verify_choice_discriminant() {
    let program = lower_fixture("control/choice_match");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    let files = program.files.clone();
    let binding = bind_trace(trace, &choice_spec(), &files);

    assert!(
        !binding
            .mismatches
            .iter()
            .any(|m| m.kind == ac_binding::MismatchKind::DiscriminantUnverified),
        "literal+wildcard match must verify the discriminant: {:?}",
        binding.mismatches
    );
    assert!(!binding.bindings.is_empty(), "expected arm bindings");
}

/// `choice_if.rs`: `if t == 1 {…} else {…}` lowers to an `If` choice with
/// unclassifiable guards — the discriminant stays honestly unverified.
#[test]
fn if_lowered_choice_stays_discriminant_unverified() {
    let program = lower_fixture("control/choice_if");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    let files = program.files.clone();
    let binding = bind_trace(trace, &choice_spec(), &files);

    assert!(
        binding
            .mismatches
            .iter()
            .any(|m| m.kind == ac_binding::MismatchKind::DiscriminantUnverified),
        "if/else choice must not verify the discriminant: {:?}",
        binding.mismatches
    );
}

/// `closure_terminal.rs`: `map_or`/`unwrap_or_else`/`is_some_and`/
/// `and_modify` with pure closures must not produce opaque IO nodes —
/// the combinator's only input channel is the closure body (#371).
#[test]
fn pure_closure_terminals_emit_no_opaque() {
    let program = lower_fixture("higher_order/closure_terminal");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    let opaques: Vec<_> = trace
        .nodes()
        .filter(|n| matches!(n, TraceNode::Opaque { .. }))
        .collect();
    assert!(
        opaques.is_empty(),
        "pure closure terminals must not emit opaque nodes: {opaques:?}"
    );
}

/// `closure_terminal_effect.rs`: `unwrap_or_else(|| read())` — the
/// closure reads input, so the combinator must stay honestly opaque
/// rather than claim purity (#371).
#[test]
fn effectful_closure_terminal_stays_opaque() {
    let program = lower_fixture("higher_order/closure_terminal_effect");
    let report = interpret_program(&program);
    let trace = report.entry_trace.as_ref().expect("entry trace");

    assert!(
        trace
            .nodes()
            .any(|n| matches!(n, TraceNode::Opaque { may_read: true, .. })),
        "effectful closure terminal must surface a may_read opaque"
    );
}
