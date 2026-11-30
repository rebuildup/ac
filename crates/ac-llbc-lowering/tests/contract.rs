//! Contract tests: real Charon `.llbc` fixtures must lower to a
//! [`ac_frontend::Program`] that passes `Program::validate`, keeps direct
//! calls resolvable, maps control flow to structured IR, and degrades
//! unrepresentable constructs to `Opaque` operations instead of failing.

use std::collections::BTreeSet;
use std::path::Path;

use ac_frontend::{InstrKind, Program};
use ac_llbc_lowering::{DiagnosticKind, lower_str};

/// `.llbc` fixtures shared with the `ac-llbc` crate plus `extra.llbc`,
/// generated locally with `charon rustc -- extra.rs` (Charon 0.1.331).
fn fixture(path: &str) -> String {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let local = base.join(path);
    if local.exists() {
        return std::fs::read_to_string(&local)
            .unwrap_or_else(|e| panic!("read {}: {e}", local.display()));
    }
    let shared = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../ac-llbc/tests/fixtures")
        .join(path);
    std::fs::read_to_string(&shared).unwrap_or_else(|e| panic!("read {}: {e}", shared.display()))
}

fn lower_fixture(path: &str) -> ac_llbc_lowering::LoweringOutcome {
    let text = fixture(path);
    lower_str(&text).unwrap_or_else(|e| panic!("lowering {path} failed: {e}"))
}

/// All instruction kinds reachable in a function body (recursing into
/// structured blocks).
fn instr_kinds(function: &ac_frontend::Function) -> BTreeSet<&'static str> {
    fn walk(block: &ac_frontend::Block, out: &mut BTreeSet<&'static str>) {
        for instr in &block.instrs {
            let name = match &instr.kind {
                InstrKind::Const { .. } => "const",
                InstrKind::Unary { .. } => "unary",
                InstrKind::Binary { .. } => "binary",
                InstrKind::Cast { .. } => "cast",
                InstrKind::Aggregate { .. } => "aggregate",
                InstrKind::Project { .. } => "project",
                InstrKind::Ref { .. } => "ref",
                InstrKind::Read { .. } => "read",
                InstrKind::Store { .. } => "store",
                InstrKind::Call { .. } => "call",
                InstrKind::Drop { .. } => "drop",
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    walk(then_block, out);
                    if let Some(else_block) = else_block {
                        walk(else_block, out);
                    }
                    "if"
                }
                InstrKind::Loop { body, .. } => {
                    walk(body, out);
                    "loop"
                }
                InstrKind::Match { arms, .. } => {
                    for arm in arms {
                        walk(&arm.body, out);
                    }
                    "match"
                }
                InstrKind::Break { .. } => "break",
                InstrKind::Continue { .. } => "continue",
                InstrKind::Phi { .. } => "phi",
                InstrKind::Return { .. } => "return",
                InstrKind::Abort { .. } => "abort",
                InstrKind::Opaque { .. } => "opaque",
            };
            out.insert(name);
        }
    }
    let mut out = BTreeSet::new();
    walk(&function.body, &mut out);
    out
}

fn all_instr_kinds(program: &Program) -> BTreeSet<&'static str> {
    let mut out = BTreeSet::new();
    for function in &program.functions {
        out.extend(instr_kinds(function));
    }
    out
}

fn opaque_ops(program: &Program) -> BTreeSet<String> {
    fn walk(block: &ac_frontend::Block, out: &mut BTreeSet<String>) {
        for instr in &block.instrs {
            if let InstrKind::Opaque { op } = &instr.kind {
                out.insert(op.operation.clone());
            }
            match &instr.kind {
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    walk(then_block, out);
                    if let Some(b) = else_block {
                        walk(b, out);
                    }
                }
                InstrKind::Loop { body, .. } => walk(body, out),
                InstrKind::Match { arms, .. } => {
                    for arm in arms {
                        walk(&arm.body, out);
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = BTreeSet::new();
    for function in &program.functions {
        walk(&function.body, &mut out);
    }
    out
}

#[test]
fn min_lowers_empty_main() {
    let outcome = lower_fixture("min.llbc");
    assert_eq!(outcome.stats.functions_lowered, 1);
    assert_eq!(outcome.stats.dedup_unresolved, 0);
    let program = &outcome.program;
    assert_eq!(program.functions.len(), 1);
    assert_eq!(program.functions[0].name, "min::main");
    assert!(program.entry.is_some());
    let kinds = all_instr_kinds(program);
    assert!(kinds.contains("return"));
    // `fn main() {}` lowers with no opaque instructions.
    assert!(kinds.is_disjoint(&["opaque"].into_iter().collect()));
    // NOTE: `Program` is not round-trippable through serde today —
    // `Projection::Field(u32)` is a tagged newtype variant serde cannot
    // serialize. Validation on the in-memory program is the contract.
}

#[test]
fn arith_lowers_loop_call_and_assert() {
    let outcome = lower_fixture("arith.llbc");
    // Two local functions (bump, main); core intrinsics are external.
    assert_eq!(outcome.stats.functions_lowered, 2);
    assert!(outcome.stats.functions_external > 0);
    assert_eq!(outcome.stats.dedup_unresolved, 0);
    let program = &outcome.program;
    let kinds = all_instr_kinds(program);
    for expected in ["loop", "match", "call", "binary", "store", "read", "return"] {
        assert!(kinds.contains(expected), "missing instr kind {expected}");
    }
    // The `add_with_overflow` intrinsic is not local: its call must not
    // resolve to a Direct target.
    for function in &program.functions {
        fn check(block: &ac_frontend::Block) {
            for instr in &block.instrs {
                if let InstrKind::Call { target, .. } = &instr.kind {
                    assert!(
                        matches!(
                            target,
                            ac_frontend::CallTarget::Direct { .. }
                                | ac_frontend::CallTarget::External { .. }
                        ),
                        "unexpected dynamic call target"
                    );
                }
                match &instr.kind {
                    InstrKind::If {
                        then_block,
                        else_block,
                        ..
                    } => {
                        check(then_block);
                        if let Some(b) = else_block {
                            check(b);
                        }
                    }
                    InstrKind::Loop { body, .. } => check(body),
                    InstrKind::Match { arms, .. } => {
                        for arm in arms {
                            check(&arm.body);
                        }
                    }
                    _ => {}
                }
            }
        }
        check(&function.body);
    }
    // Overflow asserts and the external intrinsic call degrade to opaque.
    let ops = opaque_ops(program);
    assert!(
        ops.iter().any(|op| op.contains("call")),
        "expected an opaque-wrapped external call, got {ops:?}"
    );
}

#[test]
fn ctrl_lowers_switch_to_match() {
    fn count_const(block: &ac_frontend::Block, n: &mut usize) {
        for instr in &block.instrs {
            if let InstrKind::Match { arms, .. } = &instr.kind {
                for arm in arms {
                    if matches!(arm.pattern, ac_frontend::Pattern::Const(_)) {
                        *n += 1;
                    }
                    count_const(&arm.body, n);
                }
            }
            match &instr.kind {
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    count_const(then_block, n);
                    if let Some(b) = else_block {
                        count_const(b, n);
                    }
                }
                InstrKind::Loop { body, .. } => count_const(body, n),
                _ => {}
            }
        }
    }
    let outcome = lower_fixture("ctrl.llbc");
    assert_eq!(outcome.stats.functions_lowered, 2);
    assert_eq!(outcome.stats.dedup_unresolved, 0);
    let program = &outcome.program;
    let kinds = all_instr_kinds(program);
    assert!(kinds.contains("match"));
    // i64 literal patterns must lower to `Pattern::Const` arms.
    let mut const_patterns = 0usize;
    for function in &program.functions {
        count_const(&function.body, &mut const_patterns);
    }
    assert!(const_patterns >= 2, "expected literal match arms");
}

#[test]
fn generic_lowers_without_monomorphization() {
    fn find_direct(block: &ac_frontend::Block, target: u32, found: &mut bool) {
        for instr in &block.instrs {
            if let InstrKind::Call {
                target: ac_frontend::CallTarget::Direct { function },
                ..
            } = &instr.kind
            {
                if function.0 == target {
                    *found = true;
                }
            }
            match &instr.kind {
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    find_direct(then_block, target, found);
                    if let Some(b) = else_block {
                        find_direct(b, target, found);
                    }
                }
                InstrKind::Loop { body, .. } => find_direct(body, target, found),
                InstrKind::Match { arms, .. } => {
                    for arm in arms {
                        find_direct(&arm.body, target, found);
                    }
                }
                _ => {}
            }
        }
    }
    let outcome = lower_fixture("generic.llbc");
    assert_eq!(outcome.stats.functions_lowered, 2);
    assert_eq!(outcome.stats.dedup_unresolved, 0);
    let program = &outcome.program;
    // `id<T>` keeps a generic (opaque) parameter type; the call in `main`
    // still resolves Direct to it — generics are not specialized away.
    let id_fn = program
        .functions
        .iter()
        .find(|f| f.name.ends_with("::id"))
        .expect("id function present");
    assert_eq!(id_fn.signature.params.len(), 1);
    assert!(matches!(
        id_fn.signature.params[0].value,
        _ if matches!(
            id_fn.values[id_fn.signature.params[0].value.0 as usize].ty,
            ac_frontend::Type::Opaque(_)
        )
    ));
    // A Direct call edge from main to id exists.
    let main_fn = program
        .functions
        .iter()
        .find(|f| f.name.ends_with("::main"))
        .expect("main present");
    let id_index = program
        .functions
        .iter()
        .position(|f| std::ptr::eq(f, id_fn))
        .expect("id index");
    let mut found_direct = false;
    find_direct(
        &main_fn.body,
        u32::try_from(id_index).unwrap_or(u32::MAX),
        &mut found_direct,
    );
    assert!(found_direct, "expected a Direct call to id");
    let _ = main_fn;
}

#[test]
fn extra_fixture_lowers_rich_body() {
    let outcome = lower_fixture("extra.llbc");
    assert_eq!(outcome.stats.functions_lowered, 3);
    assert_eq!(outcome.stats.dedup_unresolved, 0);
    let program = &outcome.program;
    let kinds = all_instr_kinds(program);
    for expected in ["loop", "match", "call", "binary", "store", "read", "return"] {
        assert!(kinds.contains(expected), "missing instr kind {expected}");
    }
    // `v[1]` indexing lowers to a bounds-check Assert → `if` + panic call.
    assert!(kinds.contains("if"));
    // `println!` is external: opaque-wrapped call.
    let ops = opaque_ops(program);
    assert!(
        ops.iter().any(|op| op.contains("call")),
        "expected opaque-wrapped external call, got {ops:?}"
    );
    // Every function validates (lower() already ran Program::validate).
    program.validate().expect("program validates");
}

#[test]
fn extra_fixture_lowers_ref_rvalues() {
    // `v[1]`-style indexing and `&mut` borrows lower `llbc.rvalue::ref`
    // to the dedicated `InstrKind::Ref` — never to an opaque op.
    let outcome = lower_fixture("extra.llbc");
    let kinds = all_instr_kinds(&outcome.program);
    assert!(kinds.contains("ref"), "expected ref instrs, got {kinds:?}");
    let ops = opaque_ops(&outcome.program);
    assert!(
        !ops.iter().any(|op| op.contains("rvalue::ref")),
        "ref rvalue must not stay opaque, got {ops:?}"
    );
}

#[test]
fn break_continue_resolve_inside_nested_blocks() {
    // `lower_block_to` must keep the label environment while lowering
    // nested blocks: `break`/`continue` inside switch arms and nested
    // scopes resolve to structured `Break`/`Continue` instructions —
    // never to `break_oob`/`continue_oob` opaque fallbacks.
    for name in ["arith.llbc", "extra.llbc"] {
        let outcome = lower_fixture(name);
        let kinds = all_instr_kinds(&outcome.program);
        assert!(
            kinds.contains("break") && kinds.contains("continue"),
            "{name}: expected break/continue instrs, got {kinds:?}"
        );
        let ops = opaque_ops(&outcome.program);
        assert!(
            !ops.iter()
                .any(|op| op.contains("break_oob") || op.contains("continue_oob")),
            "{name}: break/continue leaked to opaque, got {ops:?}"
        );
    }
}

/// `min.llbc` with the crate-level `has_errors` flag set.
fn min_with_crate_has_errors() -> String {
    let mut doc: serde_json::Value =
        serde_json::from_str(&fixture("min.llbc")).expect("min.llbc parses");
    doc["has_errors"] = serde_json::Value::Bool(true);
    serde_json::to_string(&doc).expect("reserialize")
}

/// `min.llbc` with `has_errors` set on `fun_decls[0]` (`main`).
fn min_with_item_has_errors() -> String {
    let mut doc: serde_json::Value =
        serde_json::from_str(&fixture("min.llbc")).expect("min.llbc parses");
    doc["translated"]["fun_decls"][0]["item_meta"]["has_errors"] = serde_json::Value::Bool(true);
    serde_json::to_string(&doc).expect("reserialize")
}

#[test]
fn crate_has_errors_is_reported_not_fatal() {
    let text = min_with_crate_has_errors();
    let outcome = lower_str(&text).expect("lowering succeeds despite flag");
    assert!(
        outcome
            .diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::CrateHasErrors)
    );
    // Functions are still lowered; the flag is a diagnostic, not a filter.
    assert_eq!(outcome.stats.functions_lowered, 1);
}

#[test]
fn item_has_errors_excludes_function() {
    // min.llbc has exactly one fun_decl (index 0 = `main`).
    let text = min_with_item_has_errors();
    let outcome = lower_str(&text).expect("lowering succeeds despite flag");
    assert!(
        outcome
            .diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::ItemHasErrors)
    );
    assert_eq!(outcome.stats.functions_errored, 1);
    assert_eq!(outcome.stats.functions_lowered, 0);
    assert_eq!(outcome.program.functions, [] as [ac_frontend::Function; 0]);
    // No entry point remains.
    assert!(outcome.program.entry.is_none());
}

#[test]
fn invalid_json_and_invalid_llbc_error() {
    assert!(lower_str("not json").is_err());
    assert!(lower_str("{}").is_err());
}

#[test]
fn deeply_nested_payload_beyond_recursion_limit_lowers() {
    // RA2-5 corpus evaluation regression (issue #202, abc483_e): real
    // `.llbc` output nests deeper than serde_json's 128-level recursion
    // cap. `lower_str` parses the document twice — once typed, once as a
    // raw `Value` for dedup tables — so both entry points must tolerate
    // the depth.
    let depth = 300;
    let mut nested = serde_json::Value::Null;
    for _ in 0..depth {
        nested = serde_json::Value::Array(vec![nested]);
    }
    let mut doc: serde_json::Value =
        serde_json::from_str(&fixture("min.llbc")).expect("min.llbc parses");
    doc["translated"]["deeply_nested_future_field"] = nested;
    let text = serde_json::to_string(&doc).expect("reserialize");

    let outcome = lower_str(&text).expect("deep nesting must lower");
    assert_eq!(outcome.stats.functions_lowered, 1);
}

/// `traitcall.llbc` (generated with `charon rustc -- traitcall.rs`,
/// Charon 0.1.331) contains both a generic trait-method call
/// (`A: AsRef<[u8]>` → `a.as_ref()`, an `FnPtrKind::Trait` target) and a
/// genuine indirect call (`f(x)` through a `fn(u8) -> u8` parameter, an
/// `FnOperand::Dynamic` target).
#[test]
fn trait_dispatch_keeps_trait_method_identity() {
    let outcome = lower_fixture("traitcall.llbc");
    assert_eq!(outcome.stats.dedup_unresolved, 0);
    let ops = opaque_ops(&outcome.program);
    // The `AsRef::as_ref` trait call must surface its trait-method
    // identity instead of a bare `llbc.call::dynamic`: pre-monomorphization
    // the impl is not identifiable, so the target is `External` with the
    // canonical `<trait>::<method>` label.
    assert!(
        ops.iter()
            .any(|op| op == "llbc.call::external::core::convert::AsRef::as_ref"),
        "expected labeled AsRef::as_ref call, got {ops:?}"
    );
    // The fn-pointer parameter call stays an honest dynamic call.
    assert!(
        ops.contains("llbc.call::dynamic"),
        "expected bare dynamic call for fn-pointer operand, got {ops:?}"
    );
    // No trait call may collapse to the unlabeled dynamic op.
    assert!(
        !ops.iter().any(|op| op.starts_with("llbc.call::dynamic::")),
        "unexpected labeled dynamic op, got {ops:?}"
    );
    outcome.program.validate().expect("program validates");
}
