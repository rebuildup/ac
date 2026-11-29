//! Generation coverage: style gating, supported-fragment refusals,
//! kit-prefix byte identity (ADR-0010 D-3 regression check), and the S0
//! hard gate that std-only skeletons compile standalone.

use std::path::Path;
use std::process::Command;

use ac_analysis::{IntegerText, VersionedRef};
use ac_iogen::{GenerateError, IoStyle, ProblemSpec, generate_io};
use ac_spec::{
    ChoiceArm, Encoding, Expr, OutputSpec, ResourceLimits, SPEC_SCHEMA_VERSION, Schema, Symbol,
    SymbolType, VarRef,
};

fn sym(id: &str, display: &str, ty: SymbolType) -> Symbol {
    Symbol {
        id: id.to_owned(),
        display: display.to_owned(),
        ty,
        provenance: None,
    }
}

fn scalar(id: &str) -> Schema {
    Schema::Scalar {
        symbol: id.to_owned(),
        encoding: Encoding::Integer,
        provenance: None,
    }
}

fn int(n: i128) -> Expr {
    Expr::Int(IntegerText::from_i128(n))
}

fn var(name: &str) -> Expr {
    Expr::Var(VarRef {
        base: name.to_owned(),
        indices: Vec::new(),
    })
}

/// `N` then `Repeat(N, A_i)` — the canonical batch schema.
fn batch_spec() -> ProblemSpec {
    spec(
        Schema::Sequence {
            items: vec![
                scalar("s_n"),
                Schema::Repeat {
                    count: var("N"),
                    index: None,
                    body: Box::new(scalar("s_a")),
                    provenance: None,
                },
            ],
            provenance: None,
        },
        vec![
            sym("s_n", "N", SymbolType::Int),
            sym("s_a", "A_i", SymbolType::Int),
        ],
    )
}

/// `N` then `Repeat(N, Line(A_i))` — N lines of one integer each, the
/// shape the extractor emits for line-structured batch input.
fn line_spec() -> ProblemSpec {
    spec(
        Schema::Sequence {
            items: vec![
                scalar("s_n"),
                Schema::Repeat {
                    count: var("N"),
                    index: None,
                    body: Box::new(Schema::Line {
                        body: Box::new(scalar("s_a")),
                        provenance: None,
                    }),
                    provenance: None,
                },
            ],
            provenance: None,
        },
        vec![
            sym("s_n", "N", SymbolType::Int),
            sym("s_a", "A_i", SymbolType::Int),
        ],
    )
}

/// `abc486_d` shape (Issue #168): `N` then `Repeat(-1 + 1 + N,
/// Line(Record(L_i, P_i)))` — the extractor emits the count of
/// `L_1 P_1 \vdots L_N P_N` as `N - 1 + 1` without folding constants.
fn negative_count_spec() -> ProblemSpec {
    spec(
        Schema::Sequence {
            items: vec![
                scalar("s_n"),
                Schema::Repeat {
                    count: Expr::Add(vec![int(-1), int(1), var("N")]),
                    index: None,
                    body: Box::new(Schema::Line {
                        body: Box::new(Schema::Record {
                            fields: vec![scalar("s_l"), scalar("s_p")],
                            provenance: None,
                        }),
                        provenance: None,
                    }),
                    provenance: None,
                },
            ],
            provenance: None,
        },
        vec![
            sym("s_n", "N", SymbolType::Int),
            sym("s_l", "L_i", SymbolType::Int),
            sym("s_p", "P_i", SymbolType::Int),
        ],
    )
}

/// `K B_1 ... B_{K-1}` on one line: a trailing repeat whose count
/// references a scalar bound on the same line and can go negative.
fn negative_count_line_spec() -> ProblemSpec {
    spec(
        Schema::Line {
            body: Box::new(Schema::Sequence {
                items: vec![
                    scalar("s_k"),
                    Schema::Repeat {
                        count: Expr::Add(vec![int(-1), var("K")]),
                        index: None,
                        body: Box::new(scalar("s_b")),
                        provenance: None,
                    },
                ],
                provenance: None,
            }),
            provenance: None,
        },
        vec![
            sym("s_k", "K", SymbolType::Int),
            sym("s_b", "B_j", SymbolType::Int),
        ],
    )
}

/// `Repeat(abs(-(N)), A_i)`: `abs` has no `usize` method, so the count
/// must take the signed evaluation path even without a literal `-`.
fn abs_count_spec() -> ProblemSpec {
    spec(
        Schema::Sequence {
            items: vec![
                scalar("s_n"),
                Schema::Repeat {
                    count: Expr::Abs(Box::new(Expr::Neg(Box::new(var("N"))))),
                    index: None,
                    body: Box::new(scalar("s_a")),
                    provenance: None,
                },
            ],
            provenance: None,
        },
        vec![
            sym("s_n", "N", SymbolType::Int),
            sym("s_a", "A_i", SymbolType::Int),
        ],
    )
}

fn spec(input: Schema, symbols: Vec<Symbol>) -> ProblemSpec {
    ProblemSpec {
        schema_version: SPEC_SCHEMA_VERSION.to_owned(),
        problem: VersionedRef {
            id: "abc001_a".to_owned(),
            version: "1".to_owned(),
            digest: None,
        },
        language: "ja".to_owned(),
        symbols,
        input,
        constraints: Vec::new(),
        output: OutputSpec::default(),
        limits: ResourceLimits::default(),
        unparsed: Vec::new(),
        notes: Vec::new(),
    }
}

#[test]
fn token_style_generates_contest_reader() {
    let skel = generate_io(&batch_spec(), IoStyle::Token).unwrap();
    assert!(skel.source.contains("stdin().lock().bytes()"));
    assert!(skel.source.contains("fn read<T:std::str::FromStr>()"));
    assert!(skel.source.contains("let n: usize = read();"));
    assert!(
        skel.source
            .contains("let a: Vec<i64> = (0..n).map(|_| read()).collect();")
    );
    assert!(
        skel.source
            .contains("unimplemented!(\"solve is not implemented\")")
    );
}

#[test]
fn scanner_style_uses_scanner() {
    let skel = generate_io(&batch_spec(), IoStyle::Scanner).unwrap();
    assert!(skel.source.contains("struct Scanner"));
    assert!(skel.source.contains("let mut sc = Scanner::new();"));
    assert!(skel.source.contains("let n: usize = sc.next();"));
    assert!(
        skel.source
            .contains("let a: Vec<i64> = (0..n).map(|_| sc.next()).collect();")
    );
}

#[test]
fn line_style_reads_physical_lines() {
    let skel = generate_io(&line_spec(), IoStyle::Line).unwrap();
    assert!(skel.source.contains("fn read_vi()"));
    assert!(skel.source.contains("fn read_s()"));
    assert!(skel.source.contains("assert_eq!"));
    assert!(skel.source.contains("let n = __ac_line_0[0] as usize;"));
    assert!(
        skel.source.contains("let a: Vec<i64> = (0..n).map(|_|"),
        "generated source:\n{}",
        skel.source
    );
}

#[test]
fn negative_count_evaluates_in_i128_and_converts() {
    // Issue #168: `-1 + 1 + n` in a `usize` context does not compile
    // (`usize: Neg`). The count must be evaluated in `i128` and
    // converted, in every style.
    for style in [
        IoStyle::Token,
        IoStyle::Scanner,
        IoStyle::Line,
        IoStyle::Proconio,
    ] {
        let skel = generate_io(&negative_count_spec(), style).unwrap();
        assert!(
            skel.source.contains("usize::try_from("),
            "{style} skeleton lacks signed count conversion:\n{}",
            skel.source
        );
        assert!(
            skel.source.contains("as i128"),
            "{style} skeleton lacks i128 count evaluation:\n{}",
            skel.source
        );
        assert!(
            !skel.source.contains("(0..(-1"),
            "{style} skeleton still emits a bare negative literal:\n{}",
            skel.source
        );
    }
}

#[test]
fn negative_count_on_shared_line_compiles() {
    let skel = generate_io(&negative_count_line_spec(), IoStyle::Line).unwrap();
    assert!(
        skel.source.contains("usize::try_from("),
        "generated source:\n{}",
        skel.source
    );
}

#[test]
fn abs_count_uses_signed_evaluation() {
    // `usize` has no `abs` method; `abs(-(n))` must not render in the
    // `usize` domain.
    let skel = generate_io(&abs_count_spec(), IoStyle::Token).unwrap();
    assert!(skel.source.contains("usize::try_from("));
    assert!(skel.source.contains(".abs()"));
}

#[test]
fn safe_count_expressions_stay_in_usize_domain() {
    // Non-negative counts keep the plain `usize` rendering — no
    // try_from noise for the common case.
    let skel = generate_io(&batch_spec(), IoStyle::Token).unwrap();
    assert!(skel.source.contains("(0..n).map(|_| read()).collect()"));
    assert!(!skel.source.contains("try_from"));
}

#[test]
fn line_style_refuses_flat_schema() {
    let err = generate_io(&batch_spec(), IoStyle::Line).unwrap_err();
    assert_eq!(err, GenerateError::NoLineStructure);
}

#[test]
fn proconio_style_is_explicit_and_uses_input_macro() {
    let skel = generate_io(&batch_spec(), IoStyle::Proconio).unwrap();
    assert!(skel.source.contains("use proconio::{input"));
    assert!(skel.source.contains("input! {"));
    assert!(skel.source.contains("n: usize,"));
    assert!(skel.source.contains("a: [i64; n],"));
    assert!(!IoStyle::Proconio.is_std_only());
    assert!(IoStyle::Token.is_std_only());
    assert!(IoStyle::Scanner.is_std_only());
    assert!(IoStyle::Line.is_std_only());
}

#[test]
fn unsupported_nodes_are_refused() {
    let choice = spec(
        Schema::Choice {
            arms: vec![ChoiceArm {
                value: int(1),
                body: scalar("s_a"),
            }],
            provenance: None,
        },
        vec![sym("s_a", "A", SymbolType::Int)],
    );
    assert_eq!(
        generate_io(&choice, IoStyle::Token).unwrap_err(),
        GenerateError::UnsupportedNode("choice")
    );
    assert_eq!(
        generate_io(&choice, IoStyle::Scanner).unwrap_err(),
        GenerateError::UnsupportedNode("choice")
    );

    let until_eof = spec(
        Schema::UntilEof {
            body: Box::new(scalar("s_a")),
            provenance: None,
        },
        vec![sym("s_a", "A", SymbolType::Int)],
    );
    assert_eq!(
        generate_io(&until_eof, IoStyle::Token).unwrap_err(),
        GenerateError::UnsupportedNode("until_eof")
    );
}

#[test]
fn whitespace_bearing_tokens_are_refused_by_token_styles() {
    let s = spec(
        Schema::Scalar {
            symbol: "s_s".to_owned(),
            encoding: Encoding::String,
            provenance: None,
        },
        vec![sym(
            "s_s",
            "S",
            SymbolType::String {
                len: None,
                alphabet: None,
            },
        )],
    );
    assert!(matches!(
        generate_io(&s, IoStyle::Token),
        Err(GenerateError::UnsupportedEncoding(_))
    ));
    assert!(matches!(
        generate_io(&s, IoStyle::Scanner),
        Err(GenerateError::UnsupportedEncoding(_))
    ));
}

#[test]
fn unbound_count_variable_is_refused() {
    let s = spec(
        Schema::Repeat {
            count: var("M"),
            index: None,
            body: Box::new(scalar("s_a")),
            provenance: None,
        },
        vec![sym("s_a", "A_i", SymbolType::Int)],
    );
    assert_eq!(
        generate_io(&s, IoStyle::Token).unwrap_err(),
        GenerateError::UnboundCountVar("M".to_owned())
    );
}

#[test]
fn nested_repeats_lower_to_nested_vecs() {
    // H rows of W ints: Repeat(H, Repeat(W, A_ij)).
    let s = spec(
        Schema::Sequence {
            items: vec![
                scalar("s_h"),
                scalar("s_w"),
                Schema::Repeat {
                    count: var("H"),
                    index: None,
                    body: Box::new(Schema::Repeat {
                        count: var("W"),
                        index: None,
                        body: Box::new(scalar("s_a")),
                        provenance: None,
                    }),
                    provenance: None,
                },
            ],
            provenance: None,
        },
        vec![
            sym("s_h", "H", SymbolType::Int),
            sym("s_w", "W", SymbolType::Int),
            sym("s_a", "A_ij", SymbolType::Int),
        ],
    );
    let skel = generate_io(&s, IoStyle::Token).unwrap();
    assert!(skel.source.contains("let h: usize = read();"));
    assert!(skel.source.contains("let w: usize = read();"));
    assert!(skel.source.contains("let a: Vec<Vec<i64>> = (0..h)"));
    assert!(
        skel.source
            .contains("(0..w).map(|_| read()).collect::<Vec<i64>>()")
    );
}

#[test]
fn line_style_reads_rest_of_line_vector() {
    // `K B_1 ... B_K` on one line: scalar prefix + trailing repeat.
    let s = spec(
        Schema::Line {
            body: Box::new(Schema::Sequence {
                items: vec![
                    scalar("s_k"),
                    Schema::Repeat {
                        count: var("K"),
                        index: None,
                        body: Box::new(scalar("s_b")),
                        provenance: None,
                    },
                ],
                provenance: None,
            }),
            provenance: None,
        },
        vec![
            sym("s_k", "K", SymbolType::Int),
            sym("s_b", "B_j", SymbolType::Int),
        ],
    );
    let skel = generate_io(&s, IoStyle::Line).unwrap();
    assert!(skel.source.contains("let k = __ac_line_0[0] as usize;"));
    assert!(
        skel.source
            .contains("assert_eq!(__ac_line_0.len(), (1 + k));")
    );
    assert!(
        skel.source
            .contains("let b: Vec<i64> = __ac_line_0[1..].to_vec();")
    );
}

#[test]
fn line_style_reads_single_string_line() {
    let s = spec(
        Schema::Line {
            body: Box::new(Schema::Scalar {
                symbol: "s_s".to_owned(),
                encoding: Encoding::String,
                provenance: None,
            }),
            provenance: None,
        },
        vec![sym(
            "s_s",
            "S",
            SymbolType::String {
                len: None,
                alphabet: None,
            },
        )],
    );
    let skel = generate_io(&s, IoStyle::Line).unwrap();
    assert!(skel.source.contains("let s = read_s();"));
}

// ---------------------------------------------------------------------------
// Kit-prefix byte identity (ADR-0010 D-3 permanent regression check)
// ---------------------------------------------------------------------------

fn fixture(style: IoStyle) -> &'static str {
    match style {
        IoStyle::Token => include_str!("fixtures/atcoder-kit-27c79d7/contest.rs"),
        IoStyle::Scanner => include_str!("fixtures/atcoder-kit-27c79d7/abc.rs"),
        IoStyle::Line => include_str!("fixtures/atcoder-kit-27c79d7/line_input.rs"),
        IoStyle::Proconio => include_str!("fixtures/atcoder-kit-27c79d7/proconio.rs"),
    }
}

#[test]
fn reader_prefix_is_byte_identical_to_pinned_kit() {
    for (style, spec) in [
        (IoStyle::Token, batch_spec()),
        (IoStyle::Scanner, batch_spec()),
        (IoStyle::Line, line_spec()),
        (IoStyle::Proconio, batch_spec()),
    ] {
        let skel = generate_io(&spec, style).unwrap();
        let generated_prefix = &skel.source[..skel.source.find("fn main").unwrap()];
        let fixture_src = fixture(style);
        let fixture_prefix = &fixture_src[..fixture_src.rfind("fn main").unwrap()];
        assert_eq!(
            generated_prefix, fixture_prefix,
            "reader prefix for {style} diverged from pinned atcoder-kit"
        );
    }
}

#[test]
fn vendored_templates_match_fixtures_on_disk() {
    // The include_str! templates and the fixture copies must stay
    // byte-identical; this guards accidental edits to either side.
    for (style, file) in [
        (IoStyle::Token, "contest.rs"),
        (IoStyle::Scanner, "abc.rs"),
        (IoStyle::Line, "line_input.rs"),
        (IoStyle::Proconio, "proconio.rs"),
    ] {
        let fixture_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/atcoder-kit-27c79d7");
        let on_disk = std::fs::read_to_string(fixture_path.join(file)).unwrap();
        assert_eq!(on_disk, fixture(style), "fixture {file} out of sync");
    }
}

// ---------------------------------------------------------------------------
// S0 hard gate: std-only skeletons compile standalone with rustc.
// ---------------------------------------------------------------------------

#[test]
fn std_only_skeletons_compile_with_rustc() {
    if Command::new("rustc").arg("--version").output().is_err() {
        eprintln!("rustc not available; skipping standalone compile check");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    for (i, (style, spec)) in [
        (IoStyle::Token, batch_spec()),
        (IoStyle::Scanner, batch_spec()),
        (IoStyle::Line, line_spec()),
        // Issue #168 regressions: counts that can go negative must
        // still produce compilable skeletons in every std-only style.
        (IoStyle::Token, negative_count_spec()),
        (IoStyle::Scanner, negative_count_spec()),
        (IoStyle::Line, negative_count_spec()),
        (IoStyle::Token, negative_count_line_spec()),
        (IoStyle::Scanner, negative_count_line_spec()),
        (IoStyle::Line, negative_count_line_spec()),
        (IoStyle::Token, abs_count_spec()),
    ]
    .into_iter()
    .enumerate()
    {
        let skel = generate_io(&spec, style).unwrap();
        let path = dir.path().join(format!("skel_{}_{}.rs", style.name(), i));
        std::fs::write(&path, &skel.source).unwrap();
        let out = Command::new("rustc")
            .arg("--edition")
            .arg("2021")
            .arg(&path)
            .arg("-o")
            .arg(dir.path().join(format!("skel_{}_{}", style.name(), i)))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{style} skeleton failed to compile:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
