//! Contract tests for `ac-resource` (issue #200, RA2-3):
//!
//! - hand-built Program IR exercises the supported fragment precisely:
//!   affine loop trip counts, scalar ranges, panic/overflow propagation,
//!   and the §6.2.1 adjacency-list aggregate-cardinality contract
//!   (`sum(len(g[i])) = 2M`);
//! - lowered `.llbc` fixtures (real Charon output) must produce only
//!   contract-valid [`BoundResult`]s — degraded constructs degrade to
//!   `Unknown`/partial coverage rather than unsound claims.

use std::path::Path;
use std::time::Duration;

use ac_analysis::{
    AssumptionState, CostKind, Derivation, DischargeBasis, NumericValue,
    Termination as AcTermination,
};
use ac_frontend::Projection;
use ac_frontend::effects::{Effect, EffectSet};
use ac_frontend::function::{Block, Function, Param, Signature};
use ac_frontend::instr::{
    CallTarget, Instr, InstrKind, LoopKind, OpaqueCall, OpaqueCost, OpaqueOp, OpaqueTermination,
    PhiEdge, PhiInput, Place,
};
use ac_frontend::ops::{BinaryOp, ConstValue, IntLiteral};
use ac_frontend::program::{FunctionId, PROGRAM_IR_SCHEMA_VERSION, Program, SourceFile};
use ac_frontend::semantics::{IntSemantics, OpSemantics, OverflowPolicy};
use ac_frontend::span::{FileId, Position, SourceSpan};
use ac_frontend::types::{IntTy, Type};
use ac_frontend::values::{ValueClass, ValueId, ValueInfo, ValueOrigin};
use ac_resource::budget::AnalysisBudget;
use ac_resource::report::{analyze_program, analyze_program_with_budget};

// ---------------------------------------------------------------------
// Hand-built IR helpers (mirrors ac-frontend/tests/contract.rs style)
// ---------------------------------------------------------------------

fn file0() -> FileId {
    FileId(0)
}

fn span(line: u32) -> SourceSpan {
    SourceSpan::new(
        file0(),
        Position { line, column: 1 },
        Position { line, column: 20 },
    )
}

fn vi(ty: Type, class: ValueClass, origin: ValueOrigin) -> ValueInfo {
    ValueInfo { ty, class, origin }
}

fn scalar(ty: Type) -> ValueInfo {
    vi(ty, ValueClass::Scalar, ValueOrigin::Instruction)
}

fn instr(kind: InstrKind, produces: Option<u32>) -> Instr {
    Instr {
        span: span(1),
        macro_origin: false,
        produces: produces.map(ValueId),
        effects: EffectSet::new(),
        kind,
    }
}

fn int_const(ty: IntTy, value: i128) -> ConstValue {
    ConstValue::Int {
        ty,
        value: IntLiteral::from_i128(value),
    }
}

fn int_sem(ty: IntTy) -> OpSemantics {
    OpSemantics::Int(IntSemantics {
        ty,
        overflow: OverflowPolicy::Wrapping,
    })
}

fn cmp_sem() -> OpSemantics {
    OpSemantics::Compare
}

fn usize_ty() -> Type {
    Type::Int(IntTy::Usize)
}

fn i64_ty() -> Type {
    Type::Int(IntTy::I64)
}

fn program(functions: Vec<Function>) -> Program {
    Program {
        schema_version: PROGRAM_IR_SCHEMA_VERSION.to_owned(),
        entry: Some(FunctionId(0)),
        functions,
        files: vec![SourceFile {
            name: "test.rs".to_owned(),
        }],
    }
}

fn analyze(p: &Program) -> Vec<ac_analysis::BoundResult> {
    analyze_program(p).expect("program must validate")
}

fn result_for<'a>(
    results: &'a [ac_analysis::BoundResult],
    kind: &CostKind,
    scope_contains: &str,
) -> &'a ac_analysis::BoundResult {
    results
        .iter()
        .find(|r| &r.cost_kind == kind && r.subject.scope.contains(scope_contains))
        .unwrap_or_else(|| {
            panic!(
                "no {kind:?} result for {scope_contains:?}; got {:?}",
                results
                    .iter()
                    .map(|r| (&r.cost_kind, &r.subject.scope))
                    .collect::<Vec<_>>()
            )
        })
}

// ---------------------------------------------------------------------
// Test 1: affine `while i < n { i += 1 }` loop — trip count = n
// ---------------------------------------------------------------------
//
// Values:
//   0: param n: usize
//   1: const 0 (usize)         — loop init
//   2: const 1 (usize)         — step
//   3: phi i                   — induction variable
//   4: i_next = i + 1
//   5: cmp i < n               — guard (evaluated on phi)
//   6: i64 const 0             — return value
//
// Body shape (LoopKind::Loop + leading guard If, the canonical
// while-lowering):
//   phi i {entry: v1, back: v4}
//   v4 = v3 + v2
//   v5 = v3 < v0
//   if v5 { body: {break}? } — we use the break-on-false form:
//   if v5 { then: continue-body } else { break }
//
// To keep it minimal the "body" is empty apart from the update; the
// guard If's non-break arm contains the back-edge update instrs.

#[allow(clippy::too_many_lines)] // hand-built IR is verbose by nature
fn while_loop_function() -> Function {
    // Guard: `if (i < n) { /* rest */ } else { break }`.
    // The rest of the body holds the induction update i += 1.
    let update_block = Block::of(vec![instr(
        InstrKind::Binary {
            op: BinaryOp::Add,
            lhs: ValueId(3),
            rhs: ValueId(2),
            semantics: int_sem(IntTy::Usize),
        },
        Some(4),
    )]);
    let break_block = Block::of(vec![instr(InstrKind::Break { target: None }, None)]);
    let guard_if = instr(
        InstrKind::If {
            cond: ValueId(5),
            then_block: update_block,
            else_block: Some(break_block),
        },
        None,
    );
    let body = Block::of(vec![
        instr(
            InstrKind::Phi {
                inputs: vec![
                    PhiInput {
                        value: ValueId(1),
                        edge: PhiEdge::LoopEntry,
                    },
                    PhiInput {
                        value: ValueId(4),
                        edge: PhiEdge::LoopBackedge,
                    },
                ],
            },
            Some(3),
        ),
        instr(
            InstrKind::Binary {
                op: BinaryOp::Lt,
                lhs: ValueId(3),
                rhs: ValueId(0),
                semantics: cmp_sem(),
            },
            Some(5),
        ),
        guard_if,
    ]);
    Function {
        name: "my_crate::while_loop".to_owned(),
        library: None,
        signature: Signature {
            params: vec![Param {
                name: Some("n".to_owned()),
                value: ValueId(0),
            }],
            return_ty: i64_ty(),
        },
        values: vec![
            vi(
                usize_ty(),
                ValueClass::Length,
                ValueOrigin::Param { index: 0 },
            ),
            scalar(usize_ty()), // 1: const 0
            scalar(usize_ty()), // 2: const 1
            scalar(usize_ty()), // 3: phi i
            scalar(usize_ty()), // 4: i + 1
            scalar(Type::Bool), // 5: i < n
            scalar(i64_ty()),   // 6: return const
        ],
        body: Block::of(vec![
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::Usize, 0),
                },
                Some(1),
            ),
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::Usize, 1),
                },
                Some(2),
            ),
            instr(
                InstrKind::Loop {
                    label: None,
                    kind: LoopKind::Loop,
                    body,
                },
                None,
            ),
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::I64, 0),
                },
                Some(6),
            ),
            instr(
                InstrKind::Return {
                    value: Some(ValueId(6)),
                },
                None,
            ),
        ]),
        span: span(10),
    }
}

#[test]
fn affine_while_loop_trip_count() {
    let p = program(vec![while_loop_function()]);
    let results = analyze(&p);
    for r in &results {
        r.validate()
            .unwrap_or_else(|v| panic!("invalid result: {v:?}"));
    }
    let iters = result_for(&results, &CostKind::IterationCount, "while_loop");
    // T = max(0, ceil((n - 0)/1)) = n (usize range).
    assert!(
        matches!(
            iters.derivation,
            Derivation::Interval | Derivation::UpperBound
        ),
        "expected bounded trip count, got {:?} value={:?}",
        iters.derivation,
        iters.value
    );
    let upper = iters.value.upper.as_ref().expect("upper bound required");
    // usize::MAX is the honest upper; the symbolic expr must mention arg0.
    let sym = iters
        .value
        .symbolic
        .as_ref()
        .expect("symbolic trip count")
        .expression
        .clone();
    assert!(
        sym.contains("arg0"),
        "symbolic expr {sym:?} must mention arg0"
    );
    let _ = upper;
    assert_eq!(iters.termination, AcTermination::ProvenTerminating);
}

// ---------------------------------------------------------------------
// Test 2: adjacency-list contract — sum(len(g[i])) = 2M
// ---------------------------------------------------------------------
//
// `build(m: usize, u: usize, v: usize)`:
//   g: Vec<Vec<i32>> created empty (len 0, m members is *not* modeled —
//   we instead create g with m empty members via `Vec::with_capacity`+
//   pushes? For the contract we use the §6.2.1 shape directly:
//
//   for i in 0..m { g.push(Vec::new()) }   — optional; skip for simplicity
//   while j < m { g[u].push(v); g[v].push(u); j += 1 }
//
// Hand-built values:
//   0: param m: usize
//   1: param u: usize
//   2: param v: usize
//   3: const 0 usize          — j init
//   4: const 1 usize          — step
//   5: phi j
//   6: j + 1
//   7: j < m (bool)
//   8: g (Vec<Vec<i32>>)      — aggregate value (produced by Aggregate instr)
//   9: member g[u]  (Project Index of g by u)
//  10: member g[v]
//  11: vec elem i32 const?    — push arg value (i32 const 0)
//
// Calls:
//   g[u].push(0i32)  → External "<std[()]::vec::Vec<T>>::push"? The
//   library recognizer matches path substrings; we use
//   "alloc::vec::push" style path — see library::recognize.
//
// The receiver arg for a Member push is the *member value* (v9/v10).

fn vec_vec_ty() -> Type {
    Type::Adt {
        path: "alloc::vec::Vec<alloc::vec::Vec<i32>>".to_owned(),
        args: vec![vec_i32_ty()],
    }
}

fn vec_i32_ty() -> Type {
    Type::Adt {
        path: "alloc::vec::Vec<i32>".to_owned(),
        args: vec![],
    }
}

#[allow(clippy::too_many_lines)] // hand-built IR is verbose by nature
fn adjacency_function() -> Function {
    // Member push block: two pushes then the induction update.
    let member_pushes = Block::of(vec![
        instr(
            InstrKind::Project {
                base: ValueId(8),
                projection: Projection::Index(ValueId(1)), // g[u]
            },
            Some(9),
        ),
        instr(
            InstrKind::Call {
                target: CallTarget::External {
                    path: "alloc::vec::push".to_owned(),
                    library: None,
                },
                args: vec![ValueId(9), ValueId(11)],
            },
            None,
        ),
        instr(
            InstrKind::Project {
                base: ValueId(8),
                projection: Projection::Index(ValueId(2)), // g[v]
            },
            Some(10),
        ),
        instr(
            InstrKind::Call {
                target: CallTarget::External {
                    path: "alloc::vec::push".to_owned(),
                    library: None,
                },
                args: vec![ValueId(10), ValueId(11)],
            },
            None,
        ),
        instr(
            InstrKind::Binary {
                op: BinaryOp::Add,
                lhs: ValueId(5),
                rhs: ValueId(4),
                semantics: int_sem(IntTy::Usize),
            },
            Some(6),
        ),
    ]);
    let break_block = Block::of(vec![instr(InstrKind::Break { target: None }, None)]);
    let guard_if = instr(
        InstrKind::If {
            cond: ValueId(7),
            then_block: member_pushes,
            else_block: Some(break_block),
        },
        None,
    );
    let body = Block::of(vec![
        instr(
            InstrKind::Phi {
                inputs: vec![
                    PhiInput {
                        value: ValueId(3),
                        edge: PhiEdge::LoopEntry,
                    },
                    PhiInput {
                        value: ValueId(6),
                        edge: PhiEdge::LoopBackedge,
                    },
                ],
            },
            Some(5),
        ),
        instr(
            InstrKind::Binary {
                op: BinaryOp::Lt,
                lhs: ValueId(5),
                rhs: ValueId(0),
                semantics: cmp_sem(),
            },
            Some(7),
        ),
        guard_if,
    ]);
    Function {
        name: "my_crate::build_adj".to_owned(),
        library: None,
        signature: Signature {
            params: vec![
                Param {
                    name: Some("m".to_owned()),
                    value: ValueId(0),
                },
                Param {
                    name: Some("u".to_owned()),
                    value: ValueId(1),
                },
                Param {
                    name: Some("v".to_owned()),
                    value: ValueId(2),
                },
            ],
            return_ty: i64_ty(),
        },
        values: vec![
            vi(
                usize_ty(),
                ValueClass::Length,
                ValueOrigin::Param { index: 0 },
            ), // 0 m
            vi(
                usize_ty(),
                ValueClass::Scalar,
                ValueOrigin::Param { index: 1 },
            ), // 1 u
            vi(
                usize_ty(),
                ValueClass::Scalar,
                ValueOrigin::Param { index: 2 },
            ), // 2 v
            scalar(usize_ty()), // 3 const 0
            scalar(usize_ty()), // 4 const 1
            scalar(usize_ty()), // 5 phi j
            scalar(usize_ty()), // 6 j+1
            scalar(Type::Bool), // 7 j<m
            vi(
                vec_vec_ty(),
                ValueClass::Aggregate,
                ValueOrigin::Instruction,
            ), // 8 g
            vi(
                vec_i32_ty(),
                ValueClass::Aggregate,
                ValueOrigin::Instruction,
            ), // 9 g[u]
            vi(
                vec_i32_ty(),
                ValueClass::Aggregate,
                ValueOrigin::Instruction,
            ), // 10 g[v]
            scalar(Type::Int(IntTy::I32)), // 11 push arg
            scalar(i64_ty()),   // 12 return
        ],
        body: Block::of(vec![
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::Usize, 0),
                },
                Some(3),
            ),
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::Usize, 1),
                },
                Some(4),
            ),
            // g = Vec::<Vec<i32>>::new() — an external container `New`
            // whose produced value is declared `Vec<Vec<i32>>`; the
            // analyzer recovers `Vec<i32>` as the element type and marks
            // the allocation `Nested` (required for the member-sum
            // contract).
            instr(
                InstrKind::Call {
                    target: CallTarget::External {
                        path: "alloc::vec::new".to_owned(),
                        library: None,
                    },
                    args: vec![],
                },
                Some(8),
            ),
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::I32, 0),
                },
                Some(11),
            ),
            instr(
                InstrKind::Loop {
                    label: None,
                    kind: LoopKind::Loop,
                    body,
                },
                None,
            ),
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::I64, 0),
                },
                Some(12),
            ),
            instr(
                InstrKind::Return {
                    value: Some(ValueId(12)),
                },
                None,
            ),
        ]),
        span: span(20),
    }
}

#[test]
fn adjacency_list_member_sum_is_two_m() {
    let p = program(vec![adjacency_function()]);
    let results = analyze(&p);
    for r in &results {
        r.validate()
            .unwrap_or_else(|v| panic!("invalid result: {v:?}"));
    }
    let card = results
        .iter()
        .find(|r| {
            r.cost_kind == CostKind::Custom("aggregate_cardinality".to_owned())
                && r.subject.scope.contains("build_adj")
        })
        .expect("expected an aggregate_cardinality result for build_adj");
    // sum(len(g[i])) = member_base + member_delta = 0 + 2*arg0: the
    // symbolic bound must mention the trip-count parameter `arg0`.
    let sym = card.value.symbolic.as_ref().map_or_else(
        || panic!("expected symbolic member sum, got {:?}", card.value),
        |s| s.expression.clone(),
    );
    assert!(
        sym.contains("arg0"),
        "member-sum expr {sym:?} must be parametric in arg0 (the edge count m)"
    );
    assert!(
        matches!(
            card.derivation,
            Derivation::Interval | Derivation::UpperBound | Derivation::LowerBound
        ),
        "member sum must carry a sound bound, got {:?} sym={sym}",
        card.derivation
    );
    // The upper endpoint must be at least 2 * (usize::MAX - 1) since
    // T can be up to n and each iteration adds exactly 2.
    let upper = card.value.upper.as_ref().expect("upper bound");
    let upper_i: i128 = upper.as_str().parse().expect("integer endpoint");
    assert!(
        upper_i >= 2 * (i128::from(u64::MAX) - 1),
        "upper {upper_i} must cover 2M for M up to usize::MAX"
    );
}

// ---------------------------------------------------------------------
// Test 3: panic propagation — `i32` add with Panicking overflow inside
// a bounded loop must mark may_abort / termination stays honest.
// ---------------------------------------------------------------------

#[allow(clippy::too_many_lines)] // hand-built IR is verbose by nature
fn panicking_add_function() -> Function {
    // while i < n { x = x + 1 (panicking i32) ; i += 1 }
    // Values:
    //  0: n usize param
    //  1: i init 0
    //  2: step 1
    //  3: phi i
    //  4: i+1
    //  5: i<n
    //  6: x init 0 (i32)
    //  7: phi x
    //  8: x+1 panicking
    //  9: x_next = phi backedge value
    Function {
        name: "my_crate::panicking".to_owned(),
        library: None,
        signature: Signature {
            params: vec![Param {
                name: Some("n".to_owned()),
                value: ValueId(0),
            }],
            return_ty: i64_ty(),
        },
        values: vec![
            vi(
                usize_ty(),
                ValueClass::Length,
                ValueOrigin::Param { index: 0 },
            ),
            scalar(usize_ty()),            // 1
            scalar(usize_ty()),            // 2
            scalar(usize_ty()),            // 3 phi i
            scalar(usize_ty()),            // 4 i+1
            scalar(Type::Bool),            // 5
            scalar(Type::Int(IntTy::I32)), // 6 x init
            scalar(Type::Int(IntTy::I32)), // 7 phi x
            scalar(Type::Int(IntTy::I32)), // 8 x+1
            scalar(i64_ty()),              // 9 ret
            scalar(Type::Int(IntTy::I32)), // 10 const 1 (i32 step for x)
        ],
        body: {
            let add_block = Block::of(vec![
                instr(
                    InstrKind::Binary {
                        op: BinaryOp::Add,
                        lhs: ValueId(7),
                        rhs: ValueId(10),
                        semantics: OpSemantics::Int(IntSemantics {
                            ty: IntTy::I32,
                            overflow: OverflowPolicy::Panicking,
                        }),
                    },
                    Some(8),
                ),
                instr(
                    InstrKind::Binary {
                        op: BinaryOp::Add,
                        lhs: ValueId(3),
                        rhs: ValueId(2),
                        semantics: int_sem(IntTy::Usize),
                    },
                    Some(4),
                ),
            ]);
            let brk = Block::of(vec![instr(InstrKind::Break { target: None }, None)]);
            let gif = instr(
                InstrKind::If {
                    cond: ValueId(5),
                    then_block: add_block,
                    else_block: Some(brk),
                },
                None,
            );
            Block::of(vec![
                instr(
                    InstrKind::Const {
                        value: int_const(IntTy::Usize, 0),
                    },
                    Some(1),
                ),
                instr(
                    InstrKind::Const {
                        value: int_const(IntTy::Usize, 1),
                    },
                    Some(2),
                ),
                instr(
                    InstrKind::Const {
                        value: int_const(IntTy::I32, 0),
                    },
                    Some(6),
                ),
                instr(
                    InstrKind::Const {
                        value: int_const(IntTy::I32, 1),
                    },
                    Some(10),
                ),
                instr(
                    InstrKind::Loop {
                        label: None,
                        kind: LoopKind::Loop,
                        body: Block::of(vec![
                            instr(
                                InstrKind::Phi {
                                    inputs: vec![
                                        PhiInput {
                                            value: ValueId(1),
                                            edge: PhiEdge::LoopEntry,
                                        },
                                        PhiInput {
                                            value: ValueId(4),
                                            edge: PhiEdge::LoopBackedge,
                                        },
                                    ],
                                },
                                Some(3),
                            ),
                            instr(
                                InstrKind::Phi {
                                    inputs: vec![
                                        PhiInput {
                                            value: ValueId(6),
                                            edge: PhiEdge::LoopEntry,
                                        },
                                        PhiInput {
                                            value: ValueId(8),
                                            edge: PhiEdge::LoopBackedge,
                                        },
                                    ],
                                },
                                Some(7),
                            ),
                            instr(
                                InstrKind::Binary {
                                    op: BinaryOp::Lt,
                                    lhs: ValueId(3),
                                    rhs: ValueId(0),
                                    semantics: cmp_sem(),
                                },
                                Some(5),
                            ),
                            gif,
                        ]),
                    },
                    None,
                ),
                instr(
                    InstrKind::Const {
                        value: int_const(IntTy::I64, 0),
                    },
                    Some(9),
                ),
                instr(
                    InstrKind::Return {
                        value: Some(ValueId(9)),
                    },
                    None,
                ),
            ])
        },
        span: span(30),
    }
}

#[test]
fn panicking_overflow_is_detected() {
    let p = program(vec![panicking_add_function()]);
    let results = analyze(&p);
    for r in &results {
        r.validate()
            .unwrap_or_else(|v| panic!("invalid result: {v:?}"));
    }
    // The i32 accumulator overflows for large n → may_abort must be
    // visible somewhere: either termination is not Proven or an
    // unresolved/coverage note exists. We assert at minimum that the
    // result set is contract-valid (checked above) and that steps do
    // not claim a finite upper smaller than the loop could reach —
    // i.e. derivation must not be Exact.
    let steps = result_for(&results, &CostKind::AbstractSteps, "panicking");
    assert_ne!(steps.derivation, Derivation::Exact);
}

// ---------------------------------------------------------------------
// Test 4: lowered .llbc fixtures — graceful degradation, contract-valid
// ---------------------------------------------------------------------

fn fixture(path: &str) -> String {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let local = base.join(path);
    if local.exists() {
        return std::fs::read_to_string(&local).expect("read fixture");
    }
    let shared = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../ac-llbc/tests/fixtures")
        .join(path);
    std::fs::read_to_string(&shared).expect("read shared fixture")
}

#[test]
fn lowered_adj_llbc_produces_valid_results() {
    let text = fixture("loop/adj.llbc");
    let outcome = ac_llbc_lowering::lower_str(&text).expect("lowering must succeed");
    let results = analyze_program(&outcome.program).expect("lowered program must validate");
    assert!(!results.is_empty(), "expected bound results");
    for r in &results {
        r.validate()
            .unwrap_or_else(|v| panic!("invalid BoundResult for {}: {v:?}", r.subject.scope));
    }
    // Degraded constructs must never produce a finite *unsound* claim:
    // every result is either Unknown, one-sided, or carries coverage
    // gaps/unresolved items. We assert the weaker universal property:
    // validation passes and no result claims Exact on a symbolic expr.
    for r in &results {
        if r.derivation == Derivation::Exact {
            assert!(
                r.value.symbolic.is_none(),
                "Exact + symbolic is suspicious for lowered IR: {r:?}"
            );
        }
    }
}

#[test]
fn lowered_shared_fixtures_produce_valid_results() {
    for name in ["min.llbc", "arith.llbc", "ctrl.llbc", "generic.llbc"] {
        let text = fixture(name);
        let outcome = ac_llbc_lowering::lower_str(&text)
            .unwrap_or_else(|e| panic!("lowering {name} failed: {e}"));
        let results = analyze_program(&outcome.program)
            .unwrap_or_else(|e| panic!("analyzing {name} failed: {e:?}"));
        for r in &results {
            r.validate().unwrap_or_else(|v| {
                panic!("invalid BoundResult ({name}) {}: {v:?}", r.subject.scope)
            });
        }
    }
}

// ---------------------------------------------------------------------
// Test 4b: gap-closure fixtures — cell-frame while loops, `Range`-for
// and slice-`for` trip counts on real Charon output (issue #143).
// ---------------------------------------------------------------------

/// Lower `name.llbc`, analyze, and return the results (all validated).
fn lowered_results(name: &str) -> Vec<ac_analysis::BoundResult> {
    let text = fixture(name);
    let outcome = ac_llbc_lowering::lower_str(&text)
        .unwrap_or_else(|e| panic!("lowering {name} failed: {e}"));
    let results = analyze_program(&outcome.program)
        .unwrap_or_else(|e| panic!("analyzing {name} failed: {e:?}"));
    for r in &results {
        r.validate()
            .unwrap_or_else(|v| panic!("invalid BoundResult ({name}) {}: {v:?}", r.subject.scope));
    }
    results
}

/// `for i in 0..n` — the `collect::into_iter` + `range::next` lowering
/// must yield a proven trip count `max(0, n - 0)`.
#[test]
fn lowered_range_for_trip_count() {
    let results = lowered_results("loop/mini_for.llbc");
    let iters = result_for(&results, &CostKind::IterationCount, "sum_range");
    assert!(
        matches!(
            iters.derivation,
            Derivation::Interval | Derivation::UpperBound
        ),
        "expected bounded trip count, got {:?} value={:?}",
        iters.derivation,
        iters.value
    );
    assert_eq!(iters.termination, AcTermination::ProvenTerminating);
}

/// `while i < n { i += 1 }` lowered to memory-cell frames (no `Phi`)
/// must still recover the affine trip count.
#[test]
fn lowered_cell_while_trip_count() {
    let results = lowered_results("loop/mini_while.llbc");
    let iters = result_for(&results, &CostKind::IterationCount, "count_up");
    assert!(
        matches!(
            iters.derivation,
            Derivation::Interval | Derivation::UpperBound
        ),
        "expected bounded trip count, got {:?} value={:?}",
        iters.derivation,
        iters.value
    );
    assert_eq!(iters.termination, AcTermination::ProvenTerminating);
}

/// `while let Some(x) = v.pop()` drain loops lower to the same
/// `Option`-producing opaque-call guard shape as iterator `next`.
/// When the body cannot re-add elements, the trip count is the
/// container's entry length — here an untracked parameter, so the
/// universal symbolic `usize` bound (any length is `≤ usize::MAX`).
/// `drain_deque` re-pushes `x - 1` inside the body, so its run can
/// exceed the entry length and no static trip count exists: the loop
/// must degrade to `Unknown`/`MayDiverge` rather than claim the old
/// unsound `usize::MAX` premise (issue #395).
#[test]
fn lowered_drain_while_trip_count() {
    let results = lowered_results("loop/drain_while.llbc");

    let iters = result_for(&results, &CostKind::IterationCount, "drain_vec");
    assert!(
        matches!(
            iters.derivation,
            Derivation::Interval | Derivation::UpperBound
        ),
        "drain_vec: non-re-adding drain must bound, got {:?} value={:?}",
        iters.derivation,
        iters.value
    );
    assert_eq!(iters.termination, AcTermination::ProvenTerminating);

    let iters = result_for(&results, &CostKind::IterationCount, "drain_deque");
    assert_eq!(
        iters.derivation,
        Derivation::Unknown,
        "drain_deque: re-pushing drain must not bound, got {:?} value={:?}",
        iters.derivation,
        iters.value
    );
    assert_eq!(
        iters.termination,
        AcTermination::MayDiverge,
        "drain_deque: unbounded drain must not claim termination"
    );
}

/// `for (i, &x) in src.iter().enumerate()` whose body stores through
/// `dst[i].v = x` — a `Vec::index_mut` opaque call whose `&mut`
/// result flows into a deref-store. The store's referent lives in
/// the container alloc namespace and cannot alias the iterator cell,
/// so the iter trip bound must survive (issue #391).
#[test]
fn lowered_iter_alias_store_trip_count() {
    let results = lowered_results("iterators/iter_alias_store.llbc");
    let iters = result_for(&results, &CostKind::IterationCount, "fill");
    assert!(
        matches!(
            iters.derivation,
            Derivation::Interval | Derivation::UpperBound
        ),
        "index_mut store must not block the iter bound, got {:?} value={:?}",
        iters.derivation,
        iters.value
    );
    assert_eq!(iters.termination, AcTermination::ProvenTerminating);
}

/// `for x in &nums` over a function-local `Vec` bounds via the tracked
/// container length; `for x in v` over a `&[i64]` *parameter* has an
/// untracked length, so the iterator gets the universal symbolic
/// `usize` end — the only claim is the trivial `usize::MAX` upper
/// bound, never a precise length (issue #217).
#[test]
fn lowered_slice_for_bounds() {
    let results = lowered_results("loop/slice_for.llbc");
    let local = result_for(&results, &CostKind::IterationCount, "sum_local");
    assert!(
        matches!(
            local.derivation,
            Derivation::Interval | Derivation::UpperBound
        ),
        "local Vec slice-for must bound, got {:?} value={:?}",
        local.derivation,
        local.value
    );
    let param = result_for(&results, &CostKind::IterationCount, "sum_slice");
    let upper_i: Option<i128> = param
        .value
        .upper
        .as_ref()
        .map(|u| u.as_str().parse().expect("integer endpoint"));
    assert!(
        matches!(
            param.derivation,
            Derivation::Interval | Derivation::UpperBound | Derivation::Exact
        ) && upper_i == Some(i128::from(u64::MAX)),
        "param slice-for must claim only the universal usize::MAX bound, got {:?} value={:?}",
        param.derivation,
        param.value
    );
}

// ---------------------------------------------------------------------
// Test 5: opaque-wrapped external calls route to library models
// ---------------------------------------------------------------------
//
// Real producers (the llbc lowering) emit *every* external call as
// `InstrKind::Opaque` with an embedded `OpaqueCall`. The interpreter
// must route recognized std container ops to the §6.2.1 delta models
// and classified panic/unwrap calls to abort/simple handling — this
// function exercises the full chain `Ref` → `index_mut` → member `push`
// entirely through opaque ops, mirroring `g[u].push(x)` in a `for`
// loop over `0..m`.

/// An `Opaque` instruction wrapping an external call, as the llbc
/// lowering emits it (`llbc.call::external::<path>`).
fn opaque_external(path: &str, args: &[u32], produces: Option<u32>) -> Instr {
    let mut it = instr(
        InstrKind::Opaque {
            op: OpaqueOp {
                operation: format!("llbc.call::external::{path}"),
                call: Some(OpaqueCall {
                    target: CallTarget::External {
                        path: path.to_owned(),
                        library: None,
                    },
                    args: args.iter().copied().map(ValueId).collect(),
                }),
                cost: OpaqueCost::Assumed {
                    assumption: "test-opaque-cost".to_owned(),
                },
                termination: OpaqueTermination::Assumed {
                    assumption: "test-opaque-term".to_owned(),
                },
            },
        },
        produces,
    );
    it.effects = EffectSet::of([Effect::ExternalEffect, Effect::Unknown]);
    it
}

fn ref_ty(pointee: Type) -> Type {
    Type::Ref {
        mutable: true,
        pointee: Box::new(pointee),
    }
}

/// `build(m, u)`: `while j < m { g[u].push(0i32); j += 1 }` where `g`
/// is `Vec<Vec<i32>>` — every container op is an opaque external call
/// and every borrow is an `InstrKind::Ref`.
///
/// Values:
///   0: m usize param, 1: u usize param
///   2: const 0, 3: const 1, 4: phi j, 5: j+1, 6: j<m
///   7: g (opaque `vec::new`), 8: `&mut g` (Ref),
///   9: `&mut g[u]` (opaque `index_mut`), 10: `&mut *v9` (Ref+Deref),
///   11: i32 const 0, 12: i64 ret
#[allow(clippy::too_many_lines)] // hand-built IR is verbose by nature
fn opaque_adjacency_function() -> Function {
    let member_ops = Block::of(vec![
        instr(
            InstrKind::Ref {
                place: Place::rooted(ValueId(7)),
            },
            Some(8),
        ),
        opaque_external("alloc::vec::index_mut", &[8, 1], Some(9)),
        instr(
            InstrKind::Ref {
                place: Place {
                    root: ValueId(9),
                    projections: vec![Projection::Deref],
                },
            },
            Some(10),
        ),
        opaque_external("alloc::vec::push", &[10, 11], None),
        instr(
            InstrKind::Binary {
                op: BinaryOp::Add,
                lhs: ValueId(4),
                rhs: ValueId(3),
                semantics: int_sem(IntTy::Usize),
            },
            Some(5),
        ),
    ]);
    let brk = Block::of(vec![instr(InstrKind::Break { target: None }, None)]);
    let guard_if = instr(
        InstrKind::If {
            cond: ValueId(6),
            then_block: member_ops,
            else_block: Some(brk),
        },
        None,
    );
    Function {
        name: "my_crate::opaque_adj".to_owned(),
        library: None,
        signature: Signature {
            params: vec![
                Param {
                    name: Some("m".to_owned()),
                    value: ValueId(0),
                },
                Param {
                    name: Some("u".to_owned()),
                    value: ValueId(1),
                },
            ],
            return_ty: i64_ty(),
        },
        values: vec![
            vi(
                usize_ty(),
                ValueClass::Length,
                ValueOrigin::Param { index: 0 },
            ), // 0 m
            vi(
                usize_ty(),
                ValueClass::Scalar,
                ValueOrigin::Param { index: 1 },
            ), // 1 u
            scalar(usize_ty()), // 2 const 0
            scalar(usize_ty()), // 3 const 1
            scalar(usize_ty()), // 4 phi j
            scalar(usize_ty()), // 5 j+1
            scalar(Type::Bool), // 6 j<m
            vi(
                vec_vec_ty(),
                ValueClass::Aggregate,
                ValueOrigin::Instruction,
            ), // 7 g
            vi(
                ref_ty(vec_vec_ty()),
                ValueClass::Reference,
                ValueOrigin::Instruction,
            ), // 8 &mut g
            vi(
                ref_ty(vec_i32_ty()),
                ValueClass::Reference,
                ValueOrigin::Instruction,
            ), // 9 &mut g[u]
            vi(
                ref_ty(vec_i32_ty()),
                ValueClass::Reference,
                ValueOrigin::Instruction,
            ), // 10 &mut *v9
            scalar(Type::Int(IntTy::I32)), // 11 push arg
            scalar(i64_ty()),   // 12 ret
        ],
        body: Block::of(vec![
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::Usize, 0),
                },
                Some(2),
            ),
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::Usize, 1),
                },
                Some(3),
            ),
            opaque_external("alloc::vec::new", &[], Some(7)),
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::I32, 0),
                },
                Some(11),
            ),
            instr(
                InstrKind::Loop {
                    label: None,
                    kind: LoopKind::Loop,
                    body: Block::of(vec![
                        instr(
                            InstrKind::Phi {
                                inputs: vec![
                                    PhiInput {
                                        value: ValueId(2),
                                        edge: PhiEdge::LoopEntry,
                                    },
                                    PhiInput {
                                        value: ValueId(5),
                                        edge: PhiEdge::LoopBackedge,
                                    },
                                ],
                            },
                            Some(4),
                        ),
                        instr(
                            InstrKind::Binary {
                                op: BinaryOp::Lt,
                                lhs: ValueId(4),
                                rhs: ValueId(0),
                                semantics: cmp_sem(),
                            },
                            Some(6),
                        ),
                        guard_if,
                    ]),
                },
                None,
            ),
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::I64, 0),
                },
                Some(12),
            ),
            instr(
                InstrKind::Return {
                    value: Some(ValueId(12)),
                },
                None,
            ),
        ]),
        span: span(40),
    }
}

#[test]
fn opaque_container_ops_reach_library_models() {
    let p = program(vec![opaque_adjacency_function()]);
    let results = analyze(&p);
    for r in &results {
        r.validate()
            .unwrap_or_else(|v| panic!("invalid result: {v:?}"));
    }
    let card = results
        .iter()
        .find(|r| {
            r.cost_kind == CostKind::Custom("aggregate_cardinality".to_owned())
                && r.subject.scope.contains("opaque_adj")
        })
        .expect("expected an aggregate_cardinality result for opaque_adj");
    // `g[u].push(..)` per iteration through opaque `index_mut`+`push`
    // and `Ref`-chased receivers must accumulate member_delta = m.
    let sym = card.value.symbolic.as_ref().map_or_else(
        || panic!("expected symbolic member sum, got {:?}", card.value),
        |s| s.expression.clone(),
    );
    assert!(
        sym.contains("arg0"),
        "member-sum expr {sym:?} must be parametric in arg0 (m)"
    );
}

// ---------------------------------------------------------------------
// Test 6: classified external calls — diverging panics and unwrap
// ---------------------------------------------------------------------

/// `f()`: an opaque `core::panicking::panic` (never returns) followed
/// by unreachable tail instructions.
fn diverging_opaque_function() -> Function {
    Function {
        name: "my_crate::diverging".to_owned(),
        library: None,
        signature: Signature {
            params: Vec::new(),
            return_ty: i64_ty(),
        },
        values: vec![scalar(i64_ty())],
        body: Block::of(vec![
            opaque_external("core::panicking::panic", &[], None),
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::I64, 0),
                },
                Some(0),
            ),
            instr(
                InstrKind::Return {
                    value: Some(ValueId(0)),
                },
                None,
            ),
        ]),
        span: span(50),
    }
}

#[test]
fn diverging_opaque_call_aborts_without_poisoning() {
    let p = program(vec![diverging_opaque_function()]);
    let results = analyze(&p);
    for r in &results {
        r.validate()
            .unwrap_or_else(|v| panic!("invalid result: {v:?}"));
    }
    // The panic path never falls through: the tail instructions are
    // unreachable, so the step count is a small constant — no `unknown`
    // cost and no divergence poison from the call itself.
    let steps = result_for(&results, &CostKind::AbstractSteps, "diverging");
    let sym = steps
        .value
        .symbolic
        .as_ref()
        .map_or_else(|| "-".to_owned(), |s| s.expression.clone());
    assert!(
        !sym.contains("unknown"),
        "diverging call must not poison cost: {sym}"
    );
    let iters = result_for(&results, &CostKind::IterationCount, "diverging");
    assert_eq!(iters.termination, AcTermination::ProvenTerminating);
}

/// `g()`: an opaque `core::option::unwrap` (returns or panics) — O(1),
/// `may_abort`, but must not poison cost or termination.
fn unwrap_opaque_function() -> Function {
    Function {
        name: "my_crate::unwrapper".to_owned(),
        library: None,
        signature: Signature {
            params: vec![Param {
                name: Some("x".to_owned()),
                value: ValueId(0),
            }],
            return_ty: usize_ty(),
        },
        values: vec![
            vi(
                usize_ty(),
                ValueClass::Scalar,
                ValueOrigin::Param { index: 0 },
            ), // 0 x
            scalar(usize_ty()), // 1 unwrap result
        ],
        body: Block::of(vec![
            opaque_external("core::option::unwrap", &[0], Some(1)),
            instr(
                InstrKind::Return {
                    value: Some(ValueId(1)),
                },
                None,
            ),
        ]),
        span: span(60),
    }
}

#[test]
fn unwrap_opaque_call_is_simple_not_opaque() {
    let p = program(vec![unwrap_opaque_function()]);
    let results = analyze(&p);
    for r in &results {
        r.validate()
            .unwrap_or_else(|v| panic!("invalid result: {v:?}"));
    }
    let steps = result_for(&results, &CostKind::AbstractSteps, "unwrapper");
    let sym = steps
        .value
        .symbolic
        .as_ref()
        .map_or_else(|| "-".to_owned(), |s| s.expression.clone());
    assert!(
        !sym.contains("unknown"),
        "unwrap must not poison cost: {sym}"
    );
    // The pinned-contract assumption is recorded for audit.
    let iters = result_for(&results, &CostKind::IterationCount, "unwrapper");
    assert_eq!(iters.termination, AcTermination::ProvenTerminating);
}

// ---------------------------------------------------------------------
// Test 7: library classification unit checks
// ---------------------------------------------------------------------

#[test]
fn library_classification_covers_std_panics_vec_ops_and_intrinsics() {
    use ac_resource::library::{self, SimpleCall};
    assert_eq!(
        library::classify("core::panicking::panic"),
        Some(SimpleCall::Diverging)
    );
    assert_eq!(
        library::classify("core::panicking::panic_bounds_check"),
        Some(SimpleCall::Diverging)
    );
    assert_eq!(
        library::classify("core::result::unwrap_failed"),
        Some(SimpleCall::Diverging)
    );
    assert_eq!(
        library::classify("core::option::unwrap"),
        Some(SimpleCall::MayAbort)
    );
    assert_eq!(
        library::classify("core::result::expect"),
        Some(SimpleCall::MayAbort)
    );
    assert_eq!(
        library::classify("core::intrinsics::add_with_overflow"),
        Some(SimpleCall::Pure)
    );
    // User symbols with colliding suffixes are never classified.
    assert_eq!(library::classify("my_crate::unwrap"), None);
    assert_eq!(library::classify("my_crate::panicking"), None);
    // Widened container whitelist.
    for path in [
        "alloc::vec::len",
        "alloc::vec::index",
        "alloc::vec::index_mut",
        "alloc::vec::from_elem",
        "alloc::vec::from_elem_global",
        "alloc::collections::vec_deque::push_back",
        "alloc::collections::vec_deque::pop_front",
    ] {
        assert!(
            library::recognize(path).is_some(),
            "{path} must be recognized"
        );
    }
    assert!(library::recognize("alloc::string::new").is_none());
    assert!(library::recognize("core::iter::range::next").is_none());
}

// ---------------------------------------------------------------------
// Issue #202: analysis budgets — degradation must stay sound
// ---------------------------------------------------------------------

/// `OpSemantics::Int` with panicking overflow — unlike wrapping ops,
/// panicking ops keep the symbolic expr for non-point ranges, which is
/// what the doubling blow-up needs.
fn int_sem_panicking(ty: IntTy) -> OpSemantics {
    OpSemantics::Int(IntSemantics {
        ty,
        overflow: OverflowPolicy::Panicking,
    })
}

/// `v_k = v_{k-1} + v_{k-1}` for k in 1..=N over param `arg0`: the
/// symbolic expr doubles in size per instruction (2^N nodes), the
/// shape that blew up real Charon-lowered IR in the RA2-5 corpus eval.
fn doubling_function(n: u32) -> Function {
    let mut instrs = Vec::with_capacity(n as usize + 2);
    let mut values = vec![vi(
        usize_ty(),
        ValueClass::Length,
        ValueOrigin::Param { index: 0 },
    )];
    for k in 1..=n {
        instrs.push(instr(
            InstrKind::Binary {
                op: BinaryOp::Add,
                lhs: ValueId(k - 1),
                rhs: ValueId(k - 1),
                semantics: int_sem_panicking(IntTy::Usize),
            },
            Some(k),
        ));
        values.push(scalar(usize_ty()));
    }
    let ret = n + 1;
    instrs.push(instr(
        InstrKind::Const {
            value: int_const(IntTy::I64, 0),
        },
        Some(ret),
    ));
    instrs.push(instr(
        InstrKind::Return {
            value: Some(ValueId(ret)),
        },
        None,
    ));
    values.push(scalar(i64_ty()));
    Function {
        name: "my_crate::doubling".to_owned(),
        library: None,
        signature: Signature {
            params: vec![Param {
                name: Some("x".to_owned()),
                value: ValueId(0),
            }],
            return_ty: i64_ty(),
        },
        values,
        body: Block::of(instrs),
        span: span(10),
    }
}

#[test]
fn exponential_expr_blowup_degrades_instead_of_hanging() {
    // 64 doublings = ~2^64 expr nodes uncapped; the node cap must cut
    // it to `Unknown` early and the run must still finish and emit only
    // contract-valid results.
    let p = program(vec![doubling_function(64)]);
    let mut analyzer = ac_resource::Analyzer::with_budget(&p, AnalysisBudget::default());
    analyzer.analyze_all();
    let state = analyzer
        .states
        .get(&FunctionId(0))
        .expect("function must be analyzed");
    assert!(
        state.expr_cap_hit,
        "the expr node cap should have fired on the doubling chain"
    );
    let results = ac_resource::report::emit_results(&analyzer);
    assert!(!results.is_empty(), "expected emitted results");
    for r in &results {
        r.validate()
            .unwrap_or_else(|v| panic!("invalid result: {v:?}"));
    }
}

#[test]
fn instruction_budget_degrades_to_unknown_results() {
    // Two abstract instructions per function: the while-loop fixture
    // aborts almost immediately. Results must still be emitted and
    // must not claim precise bounds.
    let p = program(vec![while_loop_function()]);
    let budget = AnalysisBudget {
        max_wall_time: Duration::from_secs(60),
        max_instrs_per_function: 2,
        max_expr_nodes: 8_192,
        max_state_entries: 16_384,
    };
    let results = analyze_program_with_budget(&p, budget).expect("program must validate");
    assert!(!results.is_empty(), "expected emitted results");
    for r in &results {
        r.validate()
            .unwrap_or_else(|v| panic!("invalid result: {v:?}"));
    }
    let steps = result_for(&results, &CostKind::AbstractSteps, "while_loop");
    assert_eq!(
        steps.derivation,
        Derivation::Unknown,
        "degraded cost must not claim a bound, got {:?}",
        steps.derivation
    );
    assert!(steps.value.symbolic.is_none());
    assert!(steps.value.upper.is_none());
}

// ---------------------------------------------------------------------
// Test 8: std I/O / arith / BTree / llbc-op contract coverage (issue #217)
// ---------------------------------------------------------------------
//
// Real Charon output reaches `main` through opaque external calls and
// `llbc.*` artifact ops. Each recognized path must produce an honest
// model — O(1) cheap, O(1) may-panic, environment-contract I/O,
// length-proportional, or a symbolic iterator — never silent `Unknown`.

/// An `Opaque` instruction with no embedded call, as the llbc lowering
/// emits for artifact rvalue/unop fallbacks (`llbc.rvalue::ref`, …)
/// with `OpaqueCost::Unknown`/`OpaqueTermination::Unknown`.
fn opaque_llbc(operation: &str, produces: Option<u32>) -> Instr {
    let mut it = instr(
        InstrKind::Opaque {
            op: OpaqueOp {
                operation: operation.to_owned(),
                call: None,
                cost: OpaqueCost::Unknown,
                termination: OpaqueTermination::Unknown,
            },
        },
        produces,
    );
    it.effects = EffectSet::of([Effect::ExternalEffect, Effect::Unknown]);
    it
}

/// `f()`: an `llbc.rvalue::ref` artifact op (reference materialization
/// for an unrepresentable place) — O(1), terminating, payload unknown.
fn llbc_ref_function() -> Function {
    Function {
        name: "my_crate::llbc_ref".to_owned(),
        library: None,
        signature: Signature {
            params: Vec::new(),
            return_ty: i64_ty(),
        },
        values: vec![
            scalar(Type::Opaque("llbc: ref".to_owned())), // 0 ref result
            scalar(i64_ty()),                             // 1 ret
        ],
        body: Block::of(vec![
            opaque_llbc("llbc.rvalue::ref", Some(0)),
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::I64, 0),
                },
                Some(1),
            ),
            instr(
                InstrKind::Return {
                    value: Some(ValueId(1)),
                },
                None,
            ),
        ]),
        span: span(70),
    }
}

#[test]
fn llbc_ref_opaque_op_is_modeled_cheap() {
    let p = program(vec![llbc_ref_function()]);
    let results = analyze(&p);
    for r in &results {
        r.validate()
            .unwrap_or_else(|v| panic!("invalid result: {v:?}"));
    }
    let steps = result_for(&results, &CostKind::AbstractSteps, "llbc_ref");
    let sym = steps
        .value
        .symbolic
        .as_ref()
        .map_or_else(|| "-".to_owned(), |s| s.expression.clone());
    assert!(
        !sym.contains("unknown"),
        "llbc.rvalue::ref must not poison cost: {sym}"
    );
    assert_eq!(steps.termination, AcTermination::ProvenTerminating);
    let llbc_asm = steps
        .assumptions
        .iter()
        .find(|a| a.id == "library_contract:llbc.rvalue::ref")
        .expect("the pinned-contract assumption must be recorded");
    assert_eq!(
        llbc_asm.state,
        AssumptionState::Discharged {
            basis: DischargeBasis::ContractPinned
        },
        "llbc.* op contracts are pinned by the analysis toolchain"
    );
}

/// `g(a, b)`: opaque `core::ops::arith::sub` (Cheap) and
/// `alloc::collections::btree::map::entry::or_insert` (O(log n) →
/// charged over a symbolic usize length) — both must stay modeled.
fn arith_btree_function() -> Function {
    Function {
        name: "my_crate::arith_btree".to_owned(),
        library: None,
        signature: Signature {
            params: vec![
                Param {
                    name: Some("a".to_owned()),
                    value: ValueId(0),
                },
                Param {
                    name: Some("b".to_owned()),
                    value: ValueId(1),
                },
            ],
            return_ty: i64_ty(),
        },
        values: vec![
            vi(
                i64_ty(),
                ValueClass::Scalar,
                ValueOrigin::Param { index: 0 },
            ), // 0 a
            vi(
                i64_ty(),
                ValueClass::Scalar,
                ValueOrigin::Param { index: 1 },
            ), // 1 b
            scalar(i64_ty()),                               // 2 sub result
            scalar(Type::Opaque("btree entry".to_owned())), // 3 entry result
            scalar(i64_ty()),                               // 4 ret
        ],
        body: Block::of(vec![
            opaque_external("core::ops::arith::sub", &[0, 1], Some(2)),
            opaque_external(
                "alloc::collections::btree::map::entry::or_insert",
                &[2],
                Some(3),
            ),
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::I64, 0),
                },
                Some(4),
            ),
            instr(
                InstrKind::Return {
                    value: Some(ValueId(4)),
                },
                None,
            ),
        ]),
        span: span(80),
    }
}

#[test]
fn arith_and_btree_entry_calls_are_modeled() {
    let p = program(vec![arith_btree_function()]);
    let results = analyze(&p);
    for r in &results {
        r.validate()
            .unwrap_or_else(|v| panic!("invalid result: {v:?}"));
    }
    let steps = result_for(&results, &CostKind::AbstractSteps, "arith_btree");
    let sym = steps
        .value
        .symbolic
        .as_ref()
        .map_or_else(|| "-".to_owned(), |s| s.expression.clone());
    assert!(
        !sym.contains("unknown"),
        "arith/btree externals must not poison cost: {sym}"
    );
    assert_eq!(steps.termination, AcTermination::ProvenTerminating);
}

#[test]
#[allow(clippy::too_many_lines)]
fn library_classification_covers_io_arith_btree_and_llbc_ops() {
    use ac_resource::library::{self, SimpleCall};
    // `core::ops::arith` trait shims: wrapping ops are pure O(1);
    // potentially-trapping ops are O(1) may-panic.
    assert_eq!(
        library::classify("core::ops::arith::sub"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(
        library::classify("core::ops::arith::add"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(
        library::classify("core::ops::arith::div"),
        Some(SimpleCall::MayAbort)
    );
    assert_eq!(
        library::classify("core::ops::arith::rem"),
        Some(SimpleCall::MayAbort)
    );
    // Eager O(1) helpers; lazy-closure variants stay unclassified.
    assert_eq!(
        library::classify("core::bool::then_some"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(
        library::classify("core::option::unwrap_or"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(library::classify("core::bool::then"), None);
    assert_eq!(library::classify("core::option::unwrap_or_else"), None);
    assert_eq!(
        library::classify("core::slice::last"),
        Some(SimpleCall::Cheap)
    );
    // I/O trait surface beyond `std::io`: `core::io`/`alloc::io`.
    assert_eq!(
        library::classify("core::io::write::Write::write_fmt"),
        Some(SimpleCall::Env)
    );
    assert_eq!(
        library::classify("alloc::io::buffered::bufwriter::flush"),
        Some(SimpleCall::Env)
    );
    // BTree/Hash constructors are no longer `classify`-Cheap: they are
    // claimed by `recognize` as tracked allocations (#360), while the
    // O(1) field reads (`is_empty`/`capacity`) stay Cheap.
    assert_eq!(
        library::classify("alloc::collections::btree::map::new"),
        None
    );
    assert_eq!(
        library::classify("std::collections::hash::map::HashMap::new"),
        None
    );
    assert_eq!(
        library::classify("std::collections::hash::map::is_empty"),
        Some(SimpleCall::Cheap)
    );
    // `mem::drop` is *not* O(1) in general (BTreeMap drop is O(n)) —
    // it must stay unclassified.
    assert_eq!(library::classify("core::mem::drop"), None);
    // proconio: stdin reads/lock are environment contracts;
    // `is_stdin_empty` is an O(1) probe; anything else stays unknown.
    assert_eq!(
        library::classify("proconio::source::read"),
        Some(SimpleCall::Env)
    );
    assert_eq!(
        library::classify("proconio::marker::read"),
        Some(SimpleCall::Env)
    );
    assert_eq!(
        library::classify("proconio::__acquire_global_stdin_lock"),
        Some(SimpleCall::Env)
    );
    assert_eq!(
        library::classify("proconio::is_stdin_empty"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(library::classify("proconio::marker::Marker::new"), None);
    // num-traits/num-integer scalar helpers.
    assert_eq!(
        library::classify("num_integer::gcd"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(
        library::classify("num_traits::sign::abs"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(
        library::classify("num_integer::div_floor"),
        Some(SimpleCall::MayAbort)
    );
    assert_eq!(library::classify("num_traits::cast::NumCast::from"), None);
    // O(1) may-panic indexing on slices/Vec-module paths; the generic
    // `core::ops::index` shim is impl-dependent → not `classify`.
    assert_eq!(
        library::classify("core::slice::index::index"),
        Some(SimpleCall::MayAbort)
    );
    assert_eq!(
        library::classify("alloc::vec::index::index_mut"),
        Some(SimpleCall::MayAbort)
    );
    assert_eq!(library::classify("core::ops::index::Index::index"), None);
    // Eager O(1) `Option`/`Result`/container reads; callback
    // combinators stay out of `classify` (they get `callback_apply`).
    assert_eq!(
        library::classify("core::option::is_some"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(
        library::classify("core::option::unwrap_or_default"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(
        library::classify("core::default::default"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(
        library::classify("alloc::boxed::new_uninit"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(
        library::classify("alloc::boxed::box_assume_init_into_vec_unsafe"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(library::classify("core::option::is_some_and"), None);
    assert!(library::is_callback_path("core::option::is_some_and"));
    assert!(library::is_callback_path("core::result::unwrap_or_else"));
    assert!(!library::is_callback_path("core::option::unwrap_or"));
    assert!(!library::is_callback_path("core::mem::drop"));
    // llbc artifact ops: pure O(1) ones classified; genuinely unknown
    // ones (`repeat` is O(n), `vtable_lookup` is dynamic, stmt/assert
    // fallbacks) are not.
    assert_eq!(
        library::classify_llbc_op("llbc.rvalue::ref"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(
        library::classify_llbc_op("llbc.rvalue::use"),
        Some(SimpleCall::Cheap)
    );
    assert_eq!(
        library::classify_llbc_op("llbc.unop::not"),
        Some(SimpleCall::Cheap)
    );
    // Unlowerable-operand/malformed fallbacks and opaque constants
    // produce an `Unknown` value in O(1) — cost/termination only.
    for op in [
        "llbc.call::arg",
        "llbc.const",
        "llbc.nullary",
        "llbc.discriminant",
        "llbc.unop::operand",
        "llbc.unop::malformed",
        "llbc.rvalue::malformed",
        "llbc.binop::operand",
        "llbc.binop::malformed",
        "llbc.binop::cmp",
        "llbc.binop::BitAnd",
        "llbc.aggregate",
        "llbc.aggregate::operand",
        "llbc.aggregate::malformed",
    ] {
        assert_eq!(
            library::classify_llbc_op(op),
            Some(SimpleCall::Cheap),
            "{op} must be classified cheap"
        );
    }
    assert_eq!(library::classify_llbc_op("llbc.rvalue::repeat"), None);
    assert_eq!(library::classify_llbc_op("llbc.unop::vtable_lookup"), None);
    assert_eq!(library::classify_llbc_op("llbc.stmt::call_dest"), None);
    assert_eq!(
        library::classify_llbc_op("llbc.assert::unwind_terminate"),
        None
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn linear_and_iter_models_cover_btree_and_utf8() {
    use ac_resource::domain::AbsValue;
    use ac_resource::library;
    use ac_resource::state::AbsState;
    let f = unwrap_opaque_function();
    let mut state = AbsState::new(&f);
    // Length-proportional / O(log n) externals charge a symbolic
    // usize length instead of poisoning cost.
    for path in [
        "alloc::collections::btree::map::entry",
        "alloc::collections::btree::map::entry::or_insert",
        "alloc::collections::btree::map::entry::and_modify",
        "alloc::collections::btree::map::last",
        "alloc::collections::btree::map::first",
        "alloc::collections::btree::set::pop_first",
        "core::str::converts::from_utf8",
    ] {
        assert!(
            library::linear_apply(&mut state, path, &[]),
            "{path} must get a length-proportional model"
        );
    }
    // BTree range views construct symbolic-bound iterators.
    for path in [
        "alloc::collections::btree::map::range",
        "alloc::collections::btree::map::keys",
        "alloc::collections::btree::set::range",
        // HashMap/HashSet key/value views and `BinaryHeap::drain`.
        "std::collections::hash::map::keys",
        "std::collections::hash::set::values",
        "alloc::collections::binary_heap::drain",
    ] {
        let it = instr(
            InstrKind::Opaque {
                op: OpaqueOp {
                    operation: format!("llbc.call::external::{path}"),
                    call: Some(OpaqueCall {
                        target: CallTarget::External {
                            path: path.to_owned(),
                            library: None,
                        },
                        args: Vec::new(),
                    }),
                    cost: OpaqueCost::Assumed {
                        assumption: "t".to_owned(),
                    },
                    termination: OpaqueTermination::Assumed {
                        assumption: "t".to_owned(),
                    },
                },
            },
            Some(7),
        );
        let v = library::iter_apply(&mut state, &f, path, &[], &it);
        assert!(
            matches!(v, Some(AbsValue::IterRange { .. })),
            "{path} must produce an IterRange, got {v:?}"
        );
    }
    // itertools reshaping/count-preserving adapters produce
    // `IterRange`s; consuming methods need a tracked receiver.
    for path in [
        "itertools::Itertools::unique",
        "itertools::Itertools::sorted_by",
        "itertools::Itertools::powerset",
        "itertools::Itertools::tuple_combinations",
    ] {
        let it = instr(
            InstrKind::Opaque {
                op: OpaqueOp {
                    operation: format!("llbc.call::external::{path}"),
                    call: Some(OpaqueCall {
                        target: CallTarget::External {
                            path: path.to_owned(),
                            library: None,
                        },
                        args: Vec::new(),
                    }),
                    cost: OpaqueCost::Assumed {
                        assumption: "t".to_owned(),
                    },
                    termination: OpaqueTermination::Assumed {
                        assumption: "t".to_owned(),
                    },
                },
            },
            Some(7),
        );
        let v = library::iter_apply(&mut state, &f, path, &[], &it);
        assert!(
            matches!(v, Some(AbsValue::IterRange { .. })),
            "{path} must produce an IterRange, got {v:?}"
        );
    }
    // Length-proportional / O(log n) / hash-probe externals.
    for path in [
        "std::collections::hash::map::get",
        "std::collections::hash::map::insert",
        "std::collections::hash::set::insert",
        "std::collections::hash::map::entry",
        "alloc::collections::binary_heap::push",
        "alloc::collections::binary_heap::pop",
        "core::slice::partition_point",
        "core::slice::binary_search",
        "core::slice::fill",
        "core::slice::reverse",
        "core::slice::copy_within",
        "alloc::vec::extend",
        "alloc::collections::vec_deque::eq",
        "core::hash::impls::hash",
        "alloc::fmt::format",
        "core::option::cloned",
        "alloc::str::repeat",
    ] {
        // `alloc::str::repeat` is *not* a `linear_apply` path — its cost
        // is output-length-proportional and is modeled by
        // `extended_apply` (issue #217).
        if path == "alloc::str::repeat" {
            assert!(
                !library::linear_apply(&mut state, path, &[]),
                "{path} must not be claimed by linear_apply"
            );
            continue;
        }
        assert!(
            library::linear_apply(&mut state, path, &[]),
            "{path} must get a length-proportional model"
        );
    }
    // Panicking container ops: length charge + `may_abort`.
    assert!(library::index_apply(
        &mut state,
        "std::collections::hash::map::index",
        &[]
    ));
    assert!(state.may_abort);
    assert!(library::index_apply(
        &mut state,
        "alloc::collections::btree::map::index_mut",
        &[]
    ));
    assert!(library::index_apply(
        &mut state,
        "core::ops::index::Index::index",
        &[]
    ));
    assert!(library::index_apply(
        &mut state,
        "core::slice::copy_from_slice",
        &[]
    ));
    // O(1) things must not be claimed panicking-linear.
    assert!(!library::index_apply(
        &mut state,
        "alloc::vec::index::index",
        &[]
    ));
    assert!(!library::index_apply(
        &mut state,
        "core::slice::index::index",
        &[]
    ));
    assert!(!library::index_apply(&mut state, "core::slice::len", &[]));
    // Callback combinators charge a fixed step count.
    let steps_before = state.steps.clone();
    assert!(library::callback_apply(
        &mut state,
        "core::option::is_some_and"
    ));
    assert!(library::callback_apply(
        &mut state,
        "core::result::unwrap_or_else"
    ));
    assert!(!library::callback_apply(
        &mut state,
        "core::option::unwrap_or"
    ));
    assert_ne!(state.steps, steps_before);
}

// ---------------------------------------------------------------------
// Issue #217: residual external families — mem::drop, Clone/Into
// payload moves, str::repeat, Fn* vtable shims, untracked consuming
// adapters, iterator sources, array indexing, ac_library surface.
// ---------------------------------------------------------------------

use ac_analysis::UnresolvedKind;

/// `f(x) -> i64`: runs the given opaque external calls then returns a
/// constant. `produced` assigns declared types to produced value ids
/// (ids ≥ 2); call `produces` picks the result slot.
fn residual_function(
    name: &str,
    arg_ty: Type,
    calls: Vec<(&'static str, Vec<u32>, Option<u32>)>,
    produced: &[(u32, Type)],
) -> Function {
    let mut values = vec![
        vi(arg_ty, ValueClass::Scalar, ValueOrigin::Param { index: 0 }),
        scalar(i64_ty()),
    ];
    for &(id, ref ty) in produced {
        let idx = id as usize;
        while values.len() <= idx {
            values.push(scalar(usize_ty()));
        }
        values[idx] = vi(ty.clone(), ValueClass::Scalar, ValueOrigin::Instruction);
    }
    for (_, _, prod) in &calls {
        if let Some(id) = prod {
            let idx = *id as usize;
            while values.len() <= idx {
                values.push(scalar(usize_ty()));
            }
        }
    }
    let mut instrs: Vec<Instr> = calls
        .into_iter()
        .map(|(path, args, prod)| opaque_external(path, &args, prod))
        .collect();
    instrs.push(instr(
        InstrKind::Const {
            value: int_const(IntTy::I64, 0),
        },
        Some(1),
    ));
    instrs.push(instr(
        InstrKind::Return {
            value: Some(ValueId(1)),
        },
        None,
    ));
    Function {
        name: name.to_owned(),
        library: None,
        signature: Signature {
            params: vec![Param {
                name: Some("x".to_owned()),
                value: ValueId(0),
            }],
            return_ty: i64_ty(),
        },
        values,
        body: Block::of(instrs),
        span: span(70),
    }
}

/// Asserts every `AbstractSteps`/`IterationCount` result for `scope`
/// has no cost/termination unresolved items, proves termination, and
/// carries no `unknown` in its symbolic expression.
fn assert_clean_cost_bounds(results: &[ac_analysis::BoundResult], scope: &str) {
    for r in results.iter().filter(|r| {
        r.subject.scope.contains(scope)
            && matches!(
                r.cost_kind,
                CostKind::AbstractSteps | CostKind::IterationCount
            )
    }) {
        for u in &r.unresolved {
            assert!(
                !matches!(
                    u.kind,
                    UnresolvedKind::CostComponent | UnresolvedKind::Termination
                ),
                "{scope} {:?} has unresolved {:?}: {}",
                r.cost_kind,
                u.kind,
                u.description
            );
        }
        assert_eq!(
            r.termination,
            AcTermination::ProvenTerminating,
            "{scope} {:?} must prove termination",
            r.cost_kind
        );
        if let Some(sym) = &r.value.symbolic {
            assert!(
                !sym.expression.contains("unknown"),
                "{scope} {:?} expr must not contain unknown: {}",
                r.cost_kind,
                sym.expression
            );
        }
    }
}

fn adt_ty(path: &str) -> Type {
    Type::Adt {
        path: path.to_owned(),
        args: Vec::new(),
    }
}

#[test]
fn mem_drop_scalar_payload_is_cheap() {
    let f = residual_function(
        "my_crate::drop_scalar",
        i64_ty(),
        vec![("core::mem::drop", vec![0], None)],
        &[],
    );
    let results = analyze(&program(vec![f]));
    assert_clean_cost_bounds(&results, "drop_scalar");
    let steps = result_for(&results, &CostKind::AbstractSteps, "drop_scalar");
    assert!(
        steps
            .assumptions
            .iter()
            .any(|a| a.id == "library_contract:core::mem::drop"),
        "drop contract assumption must be recorded"
    );
}

#[test]
fn mem_drop_heap_payload_is_symbolic() {
    let f = residual_function(
        "my_crate::drop_vec",
        adt_ty("alloc::vec::Vec"),
        vec![("core::mem::drop", vec![0], None)],
        &[],
    );
    let results = analyze(&program(vec![f]));
    assert_clean_cost_bounds(&results, "drop_vec");
    let steps = result_for(&results, &CostKind::AbstractSteps, "drop_vec");
    let sym = steps.value.symbolic.as_ref().map_or_else(
        || panic!("expected symbolic steps"),
        |s| s.expression.clone(),
    );
    assert!(
        sym.contains("sym"),
        "untracked drop must charge a symbolic teardown count: {sym}"
    );
}

#[test]
fn clone_and_into_are_type_directed() {
    // Scalar result → O(1) cheap contract.
    let f_scalar = residual_function(
        "my_crate::clone_scalar",
        i64_ty(),
        vec![("core::clone::Clone::clone", vec![0], Some(2))],
        &[(2, i64_ty())],
    );
    // Heap result → payload-proportional charge.
    let f_heap = residual_function(
        "my_crate::clone_vec",
        ref_ty(adt_ty("alloc::vec::Vec")),
        vec![("core::clone::Clone::clone", vec![0], Some(2))],
        &[(2, adt_ty("alloc::vec::Vec"))],
    );
    let f_into = residual_function(
        "my_crate::into_string",
        adt_ty("core::option::Option"),
        vec![("core::convert::Into::into", vec![0], Some(2))],
        &[(2, adt_ty("alloc::string::String"))],
    );
    let results = analyze(&program(vec![f_scalar, f_heap, f_into]));
    assert_clean_cost_bounds(&results, "clone_scalar");
    assert_clean_cost_bounds(&results, "clone_vec");
    assert_clean_cost_bounds(&results, "into_string");
    let heap = result_for(&results, &CostKind::AbstractSteps, "clone_vec");
    let sym = heap.value.symbolic.as_ref().map_or_else(
        || panic!("expected symbolic steps"),
        |s| s.expression.clone(),
    );
    assert!(
        sym.contains("sym"),
        "heap clone must charge a symbolic payload length: {sym}"
    );
}

#[test]
fn str_repeat_and_fn_shim_are_modeled() {
    let f_repeat = residual_function(
        "my_crate::repeat_str",
        usize_ty(),
        vec![("alloc::str::repeat", vec![0], Some(2))],
        &[(2, adt_ty("alloc::string::String"))],
    );
    let f_fn = residual_function(
        "my_crate::call_closure",
        usize_ty(),
        vec![("core::ops::function::FnMut::call_mut", vec![0], Some(2))],
        &[(2, usize_ty())],
    );
    let results = analyze(&program(vec![f_repeat, f_fn]));
    assert_clean_cost_bounds(&results, "repeat_str");
    assert_clean_cost_bounds(&results, "call_closure");
    let steps = result_for(&results, &CostKind::AbstractSteps, "call_closure");
    assert!(
        steps
            .assumptions
            .iter()
            .any(|a| a.id == "library_contract:core::ops::function::FnMut::call_mut"),
        "Fn shim contract assumption must be recorded"
    );
}

#[test]
fn untracked_consuming_adapter_and_iter_sources_are_modeled() {
    // `Iterator::collect` on an untracked receiver: symbolic remaining
    // count charge instead of Unknown.
    let f_collect = residual_function(
        "my_crate::collect_untracked",
        adt_ty("core::slice::Iter"),
        vec![(
            "core::iter::traits::iterator::Iterator::collect",
            vec![0],
            Some(2),
        )],
        &[(2, adt_ty("alloc::vec::Vec"))],
    );
    // `repeat_with` constructs an iterator with symbolic yield count.
    let f_repeat_with = residual_function(
        "my_crate::repeat_with_iter",
        usize_ty(),
        vec![(
            "core::iter::sources::repeat_with::repeat_with",
            vec![0],
            Some(2),
        )],
        &[(2, adt_ty("core::iter::sources::repeat_with::RepeatWith"))],
    );
    let results = analyze(&program(vec![f_collect, f_repeat_with]));
    assert_clean_cost_bounds(&results, "collect_untracked");
    assert_clean_cost_bounds(&results, "repeat_with_iter");
    let steps = result_for(&results, &CostKind::AbstractSteps, "collect_untracked");
    let sym = steps.value.symbolic.as_ref().map_or_else(
        || panic!("expected symbolic steps"),
        |s| s.expression.clone(),
    );
    assert!(
        sym.contains("sym"),
        "untracked collect must charge a symbolic remaining count: {sym}"
    );
    // Issue #256: the adapter's internal drive loop is not an IR
    // instruction — `IterationCount` must charge the consumed element
    // visits, never collapse to a vacuous `0` interval.
    let iters = result_for(&results, &CostKind::IterationCount, "collect_untracked");
    let iter_sym = iters.value.symbolic.as_ref().map_or_else(
        || panic!("expected symbolic iters"),
        |s| s.expression.clone(),
    );
    assert!(
        iter_sym.contains("sym"),
        "consuming adapter must charge iteration count symbolically: {iter_sym}"
    );
    assert!(
        !(iters.value.lower.as_ref().map(NumericValue::as_str) == Some("0")
            && iters.value.upper.as_ref().map(NumericValue::as_str) == Some("0")),
        "iteration_count must not be a vacuous [0,0] interval: {iter_sym}"
    );
}

/// Issue #256: an early-exit consumer (`find`) charges at most the
/// remaining count, so the modeled minimum is unreachable — the
/// report must drop lower bounds via `cost_lower_suspect` instead of
/// claiming them.
#[test]
fn early_exit_adapter_marks_cost_lower_suspect() {
    let f = residual_function(
        "my_crate::find_untracked",
        adt_ty("core::slice::Iter"),
        vec![(
            "core::iter::traits::iterator::Iterator::find",
            vec![0],
            Some(2),
        )],
        &[(2, adt_ty("core::option::Option"))],
    );
    let results = analyze(&program(vec![f]));
    for kind in [CostKind::AbstractSteps, CostKind::IterationCount] {
        let r = result_for(&results, &kind, "find_untracked");
        assert!(
            r.value.lower.is_none(),
            "{kind:?} must drop the lower bound for early-exit consumption: {:?}",
            r.value
        );
        assert!(
            matches!(r.derivation, Derivation::UpperBound | Derivation::Unknown),
            "{kind:?} derivation must degrade, got {:?}",
            r.derivation
        );
    }
}

#[test]
fn array_indexing_ac_library_and_marker_hash_are_classified() {
    use ac_resource::library::{self, SimpleCall};
    assert_eq!(
        library::classify("core::array::index_mut"),
        Some(SimpleCall::MayAbort)
    );
    assert_eq!(
        library::classify("core::array::index"),
        Some(SimpleCall::MayAbort)
    );
    assert_eq!(
        library::classify("core::marker::hash"),
        Some(SimpleCall::Cheap)
    );
    // `ac_library` crate surface gets the length-proportional model.
    let f = residual_function(
        "my_crate::segtree_set",
        usize_ty(),
        vec![("ac_library::segtree::set", vec![0], Some(2))],
        &[(2, usize_ty())],
    );
    let results = analyze(&program(vec![f]));
    assert_clean_cost_bounds(&results, "segtree_set");
}

/// `HashSet::from_iter` / `BTreeSet::from_iter` / `Vec::from_iter` over
/// `0..n`: exact `rem`-bounded consumption for sequence collections,
/// a dedup-collection contract that never claims an exact length,
/// and the btree `O(rem · log rem)` charge (issue #391).
#[test]
fn lowered_from_iter_contract() {
    let results = lowered_results("iterators/from_iter.llbc");
    let steps_expr = |scope: &str| -> String {
        let r = result_for(&results, &CostKind::AbstractSteps, scope);
        assert_eq!(
            r.termination,
            AcTermination::ProvenTerminating,
            "{scope}: from_iter must terminate"
        );
        assert!(
            matches!(
                r.derivation,
                Derivation::Interval | Derivation::UpperBound | Derivation::Exact
            ),
            "{scope}: from_iter must bound, got {:?}",
            r.derivation
        );
        r.value
            .symbolic
            .as_ref()
            .unwrap_or_else(|| panic!("{scope}: steps must be symbolic"))
            .expression
            .clone()
    };

    let btree = steps_expr("build_btreeset");
    assert!(
        btree.contains("* 64"),
        "build_btreeset: expected the btree log-factor charge (8*rem*log2(rem) fallback), got {btree}"
    );

    let hashset = steps_expr("build_hashset");
    assert!(
        hashset.contains("16 * max(0, arg0)"),
        "build_hashset: expected the linear consuming-adapter charge, got {hashset}"
    );
    assert!(
        !hashset.contains("* 64"),
        "build_hashset: dedup hash collection must not take the btree log charge, got {hashset}"
    );

    let vec = steps_expr("build_vec");
    assert!(
        vec.contains("16 * max(0, arg0)"),
        "build_vec: expected the linear consuming-adapter charge, got {vec}"
    );

    // Iterating the dedup results in `main` must stay bounded by the
    // recorded `rem` upper bound — never a fabricated `usize::MAX`-only
    // premise on the collection's length.
    let main_iters = result_for(&results, &CostKind::IterationCount, "main");
    assert_eq!(main_iters.termination, AcTermination::ProvenTerminating);
    let expr = main_iters
        .value
        .symbolic
        .as_ref()
        .expect("main iteration count must be symbolic")
        .expression
        .clone();
    assert!(
        expr.contains("max(0, sym0)")
            && expr.contains("max(0, sym1)")
            && expr.contains("max(0, sym2)"),
        "main: all three collection iterations must bound via their rem-derived lengths, got {expr}"
    );
}
