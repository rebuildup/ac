//! Contract tests for the Program IR (issue #195 acceptance criteria):
//!
//! - opaque instructions cannot yield a finite bound or termination proof
//!   without an explicit, named assumption;
//! - def-use integrity is enforced by [`Program::validate`];
//! - source spans and macro-origin flags survive a serde round-trip;
//! - a hand-built fixture (loop + resolved call + opaque call) validates.

use ac_frontend::effects::{Effect, EffectSet};
use ac_frontend::function::{Block, Function, Param, Signature};
use ac_frontend::instr::{
    CallTarget, Instr, InstrKind, Label, LoopKind, OpaqueCall, OpaqueCost, OpaqueOp,
    OpaqueTermination, PhiEdge, PhiInput, Place,
};
use ac_frontend::ops::{BinaryOp, ConstValue, IntLiteral, Projection};
use ac_frontend::program::{
    FunctionId, LibraryRef, PROGRAM_IR_SCHEMA_VERSION, Program, SourceFile, ValidationError,
};
use ac_frontend::semantics::{IntSemantics, OpSemantics, OverflowPolicy};
use ac_frontend::span::{FileId, Position, SourceSpan};
use ac_frontend::types::{FloatTy, IntTy, Type};
use ac_frontend::values::{ValueClass, ValueId, ValueInfo, ValueOrigin};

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

fn value_info(ty: Type, class: ValueClass, origin: ValueOrigin) -> ValueInfo {
    ValueInfo { ty, class, origin }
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

fn int_semantics(ty: IntTy) -> OpSemantics {
    OpSemantics::Int(IntSemantics {
        ty,
        overflow: OverflowPolicy::Wrapping,
    })
}

/// `helper(m: usize) -> i64 { 100 }` — the resolved direct-call target.
fn helper_function() -> Function {
    Function {
        name: "my_crate::helper".to_owned(),
        library: None,
        signature: Signature {
            params: vec![Param {
                name: Some("m".to_owned()),
                value: ValueId(0),
            }],
            return_ty: Type::Int(IntTy::I64),
        },
        values: vec![
            value_info(
                Type::Int(IntTy::Usize),
                ValueClass::Length,
                ValueOrigin::Param { index: 0 },
            ),
            value_info(
                Type::Int(IntTy::I64),
                ValueClass::Scalar,
                ValueOrigin::Instruction,
            ),
        ],
        body: Block::of(vec![
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::I64, 100),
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
        span: span(10),
    }
}

/// `solve(n: usize) -> i64` — a `while` loop containing a resolved call and
/// an opaque extern call. Value layout:
///
/// | id | origin      | role                                        |
/// |----|-------------|---------------------------------------------|
/// | 0  | param       | `n: usize` (Length)                         |
/// | 1  | instr       | i64 const 0                                 |
/// | 2  | instr       | usize const 0                               |
/// | 3  | instr       | bool `n > 0`                                |
/// | 4  | instr (phi) | loop accumulator                           |
/// | 5  | instr       | `helper(n)` result                          |
/// | 6  | instr       | `acc + helper(n)`                           |
/// | 7  | instr       | opaque extern result (Unclassified)        |
fn solve_values() -> Vec<ValueInfo> {
    let scalar = |ty: Type| value_info(ty, ValueClass::Scalar, ValueOrigin::Instruction);
    vec![
        value_info(
            Type::Int(IntTy::Usize),
            ValueClass::Length,
            ValueOrigin::Param { index: 0 },
        ),
        scalar(Type::Int(IntTy::I64)),   // 1: i64 const 0
        scalar(Type::Int(IntTy::Usize)), // 2: usize const 0
        scalar(Type::Bool),              // 3: bool `n > 0`
        scalar(Type::Int(IntTy::I64)),   // 4: phi accumulator
        scalar(Type::Int(IntTy::I64)),   // 5: helper(n) result
        scalar(Type::Int(IntTy::I64)),   // 6: acc + helper(n)
        value_info(
            Type::Opaque("extern_result".to_owned()),
            ValueClass::Unclassified,
            ValueOrigin::Instruction,
        ), // 7: opaque extern result
    ]
}

/// The opaque extern call inside the loop: unknown effects and cost; may not
/// terminate. Macro-origin, distinct span.
fn opaque_extern_instr() -> Instr {
    let mut it = instr(
        InstrKind::Opaque {
            op: OpaqueOp {
                operation: "extern.syscall".to_owned(),
                call: Some(OpaqueCall {
                    target: CallTarget::External {
                        path: "libc::syscall".to_owned(),
                        library: Some(LibraryRef {
                            name: "libc".to_owned(),
                            version: "0.2".to_owned(),
                        }),
                    },
                    args: vec![ValueId(0)],
                }),
                cost: OpaqueCost::Unknown,
                termination: OpaqueTermination::Unknown,
            },
        },
        Some(7),
    );
    it.effects = EffectSet::of([Effect::ExternalEffect, Effect::Unknown]);
    it.macro_origin = true;
    it.span = span(42);
    it
}

/// `while v3 { ... }` — phi merges the entry value (v1) with the back-edge
/// value (v6); body holds a resolved call, an add, and the opaque call.
fn solve_loop() -> Instr {
    let mut loop_instr = instr(
        InstrKind::Loop {
            label: Some(Label(1)),
            kind: LoopKind::While { cond: ValueId(3) },
            body: Block::of(vec![
                instr(
                    InstrKind::Phi {
                        inputs: vec![
                            PhiInput {
                                value: ValueId(1),
                                edge: PhiEdge::LoopEntry,
                            },
                            PhiInput {
                                value: ValueId(6),
                                edge: PhiEdge::LoopBackedge,
                            },
                        ],
                    },
                    Some(4),
                ),
                instr(
                    InstrKind::Call {
                        target: CallTarget::Direct {
                            function: FunctionId(1),
                        },
                        args: vec![ValueId(0)],
                    },
                    Some(5),
                ),
                instr(
                    InstrKind::Binary {
                        op: BinaryOp::Add,
                        lhs: ValueId(4),
                        rhs: ValueId(5),
                        semantics: int_semantics(IntTy::I64),
                    },
                    Some(6),
                ),
                opaque_extern_instr(),
            ]),
        },
        None,
    );
    loop_instr.span = span(20);
    loop_instr
}

fn solve_function() -> Function {
    Function {
        name: "my_crate::solve".to_owned(),
        library: None,
        signature: Signature {
            params: vec![Param {
                name: Some("n".to_owned()),
                value: ValueId(0),
            }],
            return_ty: Type::Int(IntTy::I64),
        },
        values: solve_values(),
        body: Block::of(vec![
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::I64, 0),
                },
                Some(1),
            ),
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::Usize, 0),
                },
                Some(2),
            ),
            instr(
                InstrKind::Binary {
                    op: BinaryOp::Gt,
                    lhs: ValueId(0),
                    rhs: ValueId(2),
                    semantics: OpSemantics::Compare,
                },
                Some(3),
            ),
            solve_loop(),
            instr(
                InstrKind::Return {
                    value: Some(ValueId(6)),
                },
                None,
            ),
        ]),
        span: span(5),
    }
}

fn fixture_program() -> Program {
    Program {
        schema_version: PROGRAM_IR_SCHEMA_VERSION.to_owned(),
        entry: Some(FunctionId(0)),
        functions: vec![solve_function(), helper_function()],
        files: vec![SourceFile {
            name: "main.rs".to_owned(),
        }],
    }
}

#[test]
fn fixture_program_validates() {
    let program = fixture_program();
    program.validate().unwrap_or_else(|errors| {
        panic!("fixture should validate: {errors:?}");
    });
}

#[test]
fn fixture_survives_serde_roundtrip() {
    let program = fixture_program();
    let json = serde_json::to_string_pretty(&program).unwrap();
    // Spot-check the serialized shape: internal op tags and the opaque payload.
    assert!(json.contains("\"operation\": \"opaque\""), "{json}");
    assert!(json.contains("\"operation\": \"phi\""), "{json}");
    assert!(json.contains("\"kind\": \"unknown\""), "{json}");

    let decoded: Program = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, program);
}

#[test]
fn spans_and_macro_origin_are_preserved() {
    let program = fixture_program();
    let json = serde_json::to_string(&program).unwrap();
    let decoded: Program = serde_json::from_str(&json).unwrap();

    // Find the opaque instruction (the only macro-origin one) and check its
    // span and flag survived the round-trip.
    let solve = &decoded.functions[0];
    let opaque = find_opaque(&solve.body).expect("fixture has an opaque instr");
    assert!(opaque.macro_origin);
    assert_eq!(opaque.span.file, file0());
    assert_eq!(opaque.span.start.line, 42);
    assert_eq!(opaque.span.end.line, 42);

    // And in the original, too.
    let original = find_opaque(&program.functions[0].body).unwrap();
    assert_eq!(original.span, opaque.span);
}

fn find_opaque(block: &Block) -> Option<&Instr> {
    for instr in &block.instrs {
        if instr.is_opaque() {
            return Some(instr);
        }
        match &instr.kind {
            InstrKind::If {
                then_block,
                else_block,
                ..
            } => {
                if let Some(found) = find_opaque(then_block) {
                    return Some(found);
                }
                if let Some(else_block) = else_block {
                    if let Some(found) = find_opaque(else_block) {
                        return Some(found);
                    }
                }
            }
            InstrKind::Loop { body, .. } => {
                if let Some(found) = find_opaque(body) {
                    return Some(found);
                }
            }
            InstrKind::Match { arms, .. } => {
                for arm in arms {
                    if let Some(found) = find_opaque(&arm.body) {
                        return Some(found);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Opaque contract: no unconditional finite bound / termination
// ---------------------------------------------------------------------------

#[test]
fn opaque_cost_and_termination_have_no_unconditional_finite_variant() {
    // `Unknown` claims nothing.
    let unknown_cost = OpaqueCost::Unknown;
    let unknown_term = OpaqueTermination::Unknown;
    assert!(!unknown_cost.is_unconditionally_finite());
    assert!(!unknown_term.is_unconditionally_terminating());

    // `Assumed` is still not unconditional: it is pinned to a named
    // assumption that must be discharged elsewhere before use.
    let assumed_cost = OpaqueCost::Assumed {
        assumption: "audited-extern-cost".to_owned(),
    };
    let assumed_term = OpaqueTermination::Assumed {
        assumption: "audited-extern-terminates".to_owned(),
    };
    assert!(!assumed_cost.is_unconditionally_finite());
    assert!(!assumed_term.is_unconditionally_terminating());

    // The serialized form carries no bare number: only a `kind` tag (and an
    // assumption id for `assumed`).
    let json = serde_json::to_value(&unknown_cost).unwrap();
    assert_eq!(json, serde_json::json!({"kind": "unknown"}));
    let json = serde_json::to_value(&assumed_cost).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"kind": "assumed", "assumption": "audited-extern-cost"})
    );
}

#[test]
fn unknown_effect_is_rejected_on_non_opaque_instructions() {
    let mut program = fixture_program();
    // Give the first (Const) instruction an Unknown effect.
    let first = &mut program.functions[0].body.instrs[0];
    first.effects = EffectSet::of([Effect::Unknown]);

    let errors = program.validate().unwrap_err();
    assert!(
        errors
            .iter()
            .any(|e| matches!(e, ValidationError::UnknownEffectOnKnownOp { .. })),
        "expected UnknownEffectOnKnownOp, got {errors:?}"
    );
}

#[test]
fn opaque_instruction_must_declare_effects() {
    let mut program = fixture_program();
    let opaque = find_opaque_mut(&mut program.functions[0].body).unwrap();
    opaque.effects = EffectSet::new();
    let errors = program.validate().unwrap_err();
    assert!(
        errors
            .iter()
            .any(|e| matches!(e, ValidationError::EmptyOpaqueEffects { .. })),
        "expected EmptyOpaqueEffects, got {errors:?}"
    );
}

fn find_opaque_mut(block: &mut Block) -> Option<&mut Instr> {
    for instr in &mut block.instrs {
        if instr.is_opaque() {
            return Some(instr);
        }
        match &mut instr.kind {
            InstrKind::If {
                then_block,
                else_block,
                ..
            } => {
                if let Some(found) = find_opaque_mut(then_block) {
                    return Some(found);
                }
                if let Some(else_block) = else_block {
                    if let Some(found) = find_opaque_mut(else_block) {
                        return Some(found);
                    }
                }
            }
            InstrKind::Loop { body, .. } => {
                if let Some(found) = find_opaque_mut(body) {
                    return Some(found);
                }
            }
            InstrKind::Match { arms, .. } => {
                for arm in arms {
                    if let Some(found) = find_opaque_mut(&mut arm.body) {
                        return Some(found);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Def-use integrity
// ---------------------------------------------------------------------------

#[test]
fn def_use_integrity_is_enforced() {
    // Out-of-range use.
    let mut program = fixture_program();
    program.functions[0].body.instrs[0] = instr(
        InstrKind::Unary {
            op: ac_frontend::ops::UnaryOp::Neg,
            operand: ValueId(99),
            semantics: int_semantics(IntTy::I64),
        },
        Some(1),
    );
    let errors = program.validate().unwrap_err();
    assert!(
        errors
            .iter()
            .any(|e| matches!(e, ValidationError::ValueOutOfRange { value: 99, .. })),
        "expected ValueOutOfRange, got {errors:?}"
    );

    // Duplicate definition: two instructions produce the same id.
    let mut program = fixture_program();
    program.functions[0].body.instrs.push(instr(
        InstrKind::Const {
            value: int_const(IntTy::I64, 1),
        },
        Some(1), // already produced by instrs[0]
    ));
    let errors = program.validate().unwrap_err();
    assert!(
        errors
            .iter()
            .any(|e| matches!(e, ValidationError::DuplicateDefinition { value: 1, .. })),
        "expected DuplicateDefinition, got {errors:?}"
    );

    // Instruction-origin value never produced.
    let mut program = fixture_program();
    program.functions[0].values.push(value_info(
        Type::Int(IntTy::I64),
        ValueClass::Scalar,
        ValueOrigin::Instruction,
    ));
    let errors = program.validate().unwrap_err();
    assert!(
        errors
            .iter()
            .any(|e| matches!(e, ValidationError::UnproducedValue { value: 8, .. })),
        "expected UnproducedValue, got {errors:?}"
    );
}

#[test]
fn break_outside_loop_is_rejected() {
    let mut program = fixture_program();
    // Append a bare `break` at function top level.
    program.functions[0]
        .body
        .instrs
        .push(instr(InstrKind::Break { target: None }, None));
    let errors = program.validate().unwrap_err();
    assert!(
        errors
            .iter()
            .any(|e| matches!(e, ValidationError::BreakTargetOutOfScope { .. })),
        "expected BreakTargetOutOfScope, got {errors:?}"
    );
}

#[test]
fn labeled_break_to_enclosing_loop_is_accepted() {
    // Outer labeled loop containing an inner loop whose `break` targets the
    // outer label — legal Rust, must validate.
    let inner_break = instr(
        InstrKind::Break {
            target: Some(Label(7)),
        },
        None,
    );
    let inner_loop = instr(
        InstrKind::Loop {
            label: None,
            kind: LoopKind::Loop,
            body: Block::of(vec![inner_break]),
        },
        None,
    );
    let outer_loop = instr(
        InstrKind::Loop {
            label: Some(Label(7)),
            kind: LoopKind::Loop,
            body: Block::of(vec![inner_loop]),
        },
        None,
    );

    let function = Function {
        name: "f".to_owned(),
        library: None,
        signature: Signature {
            params: Vec::new(),
            return_ty: Type::Unit,
        },
        values: Vec::new(),
        body: Block::of(vec![
            outer_loop,
            instr(InstrKind::Return { value: None }, None),
        ]),
        span: span(1),
    };
    let program = Program {
        schema_version: PROGRAM_IR_SCHEMA_VERSION.to_owned(),
        entry: None,
        functions: vec![function],
        files: vec![SourceFile {
            name: "f.rs".to_owned(),
        }],
    };
    program.validate().unwrap_or_else(|errors| {
        panic!("labeled break should validate: {errors:?}");
    });
}

#[test]
fn ref_instruction_validates_and_reports_place_uses() {
    // `let r = &mut slot; read *r` — the `Ref` kind takes a place's
    // address; `used_values` must report the place root so def-use
    // integrity covers it like `Read`/`Store`.
    let function = Function {
        name: "f".to_owned(),
        library: None,
        signature: Signature {
            params: Vec::new(),
            return_ty: Type::Unit,
        },
        values: vec![
            value_info(
                Type::Int(IntTy::Usize),
                ValueClass::Scalar,
                ValueOrigin::Instruction,
            ), // 0: slot
            value_info(
                Type::Ref {
                    mutable: true,
                    pointee: Box::new(Type::Int(IntTy::Usize)),
                },
                ValueClass::Reference,
                ValueOrigin::Instruction,
            ), // 1: &mut slot
            value_info(
                Type::Int(IntTy::Usize),
                ValueClass::Scalar,
                ValueOrigin::Instruction,
            ), // 2: *r
        ],
        body: Block::of(vec![
            instr(
                InstrKind::Const {
                    value: int_const(IntTy::Usize, 0),
                },
                Some(0),
            ),
            instr(
                InstrKind::Ref {
                    place: Place::rooted(ValueId(0)),
                },
                Some(1),
            ),
            instr(
                InstrKind::Read {
                    place: Place {
                        root: ValueId(1),
                        projections: vec![Projection::Deref],
                    },
                },
                Some(2),
            ),
            instr(InstrKind::Return { value: None }, None),
        ]),
        span: span(1),
    };
    let program = Program {
        schema_version: PROGRAM_IR_SCHEMA_VERSION.to_owned(),
        entry: None,
        functions: vec![function],
        files: vec![SourceFile {
            name: "f.rs".to_owned(),
        }],
    };
    program
        .validate()
        .unwrap_or_else(|errors| panic!("ref program must validate: {errors:?}"));
    let ref_instr = &program.functions[0].body.instrs[1];
    assert!(matches!(ref_instr.kind, InstrKind::Ref { .. }));
    assert!(ref_instr.used_values().contains(&ValueId(0)));
}

#[test]
fn block_effects_unions_nested_regions() {
    use ac_frontend::instr::block_effects;
    let program = fixture_program();
    let effects = block_effects(&program.functions[0].body);
    assert!(effects.contains(Effect::Unknown));
    assert!(effects.contains(Effect::ExternalEffect));
}

#[test]
fn integer_semantics_and_types_serialize() {
    // Width/sign/overflow are part of the instruction payload.
    let semantics = int_semantics(IntTy::I32);
    let json = serde_json::to_value(&semantics).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "kind": "int",
            "ty": "i32",
            "overflow": "wrapping"
        })
    );
    assert!(matches!(semantics, OpSemantics::Int(_)));

    // Type::Opaque round-trips and is distinguishable from concrete types.
    let ty = Type::Opaque("unresolved<T>".to_owned());
    let json = serde_json::to_string(&ty).unwrap();
    let back: Type = serde_json::from_str(&json).unwrap();
    assert_eq!(back, ty);
    assert!(matches!(back, Type::Opaque(_)));

    // Sanity: f64 constant type exists for float programs.
    let _ = FloatTy::F64;
}
