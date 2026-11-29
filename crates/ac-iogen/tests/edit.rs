//! Edit-boundary judge coverage: E5's negative cases (issue #141,
//! design doc §12.1) plus the safe-side positive paths. The judge is
//! frontend-independent — every test supplies an explicit [`EditFacts`]
//! model and no analysis frontend is involved (ADR-0010 D-4).

use ac_iogen::{
    DefScope, EditFacts, EditKind, EditPlan, EditRejection, IoStyle, Purity, SymbolFacts,
    judge_edit,
};

const HASH: u64 = 0x5eed;

fn facts() -> EditFacts {
    EditFacts {
        file_hash: HASH,
        style: IoStyle::Token,
        consume_order: vec!["N".to_owned(), "A_i".to_owned()],
        interleaved_io: false,
        line_structured: false,
        needs_line_tokens: false,
        symbols: vec![SymbolFacts {
            name: "total".to_owned(),
            def_scope: DefScope::TopLevel,
            uses: 1,
            purity: Purity::Pure,
            used_as_output_arg: true,
        }],
    }
}

fn inline_plan() -> EditPlan {
    EditPlan {
        file_hash: HASH,
        kind: EditKind::InlineOutputVar {
            symbol: "total".to_owned(),
        },
        expected_consume_order: vec!["N".to_owned(), "A_i".to_owned()],
        schema_line_structured: false,
    }
}

fn swap_plan(target: IoStyle, line_structured: bool) -> EditPlan {
    EditPlan {
        file_hash: HASH,
        kind: EditKind::SwapReader { target },
        expected_consume_order: vec!["N".to_owned(), "A_i".to_owned()],
        schema_line_structured: line_structured,
    }
}

// ---------------------------------------------------------------------------
// Positive paths
// ---------------------------------------------------------------------------

#[test]
fn inline_output_var_is_allowed_when_all_facts_hold() {
    assert_eq!(judge_edit(&facts(), &inline_plan()), Ok(()));
}

#[test]
fn reader_swap_to_std_styles_is_allowed() {
    for target in [IoStyle::Scanner, IoStyle::Token] {
        assert_eq!(judge_edit(&facts(), &swap_plan(target, false)), Ok(()));
    }
}

#[test]
fn reader_swap_to_proconio_without_interleave_is_allowed() {
    assert_eq!(
        judge_edit(&facts(), &swap_plan(IoStyle::Proconio, false)),
        Ok(())
    );
}

#[test]
fn reader_swap_to_line_with_declared_structure_is_allowed() {
    assert_eq!(
        judge_edit(&facts(), &swap_plan(IoStyle::Line, true)),
        Ok(())
    );
}

// ---------------------------------------------------------------------------
// E5 negative cases
// ---------------------------------------------------------------------------

/// E5: a plan recorded against an older file state is stale.
#[test]
fn stale_file_hash_is_rejected() {
    let mut plan = inline_plan();
    plan.file_hash = HASH + 1;
    assert_eq!(judge_edit(&facts(), &plan), Err(EditRejection::StalePlan));
}

/// E5: inlining a multiply-used variable would duplicate evaluation.
#[test]
fn multi_use_inline_is_rejected() {
    let mut f = facts();
    f.symbols[0].uses = 2;
    assert_eq!(
        judge_edit(&f, &inline_plan()),
        Err(EditRejection::MultipleUse {
            symbol: "total".to_owned(),
            uses: 2,
        })
    );
}

/// E5: a side-effecting expression cannot be moved into `println!`.
#[test]
fn impure_expression_is_rejected() {
    let mut f = facts();
    f.symbols[0].purity = Purity::Impure;
    assert_eq!(
        judge_edit(&f, &inline_plan()),
        Err(EditRejection::ImpureExpression {
            symbol: "total".to_owned(),
        })
    );
}

/// E5 §9.3: `borrow().len()` … `borrow_mut().push()` … `println!(x)` —
/// the held borrow makes inlining unsafe.
#[test]
fn borrow_hazard_is_rejected() {
    let mut f = facts();
    f.symbols[0].purity = Purity::BorrowHazard;
    assert_eq!(
        judge_edit(&f, &inline_plan()),
        Err(EditRejection::BorrowHazard {
            symbol: "total".to_owned(),
        })
    );
}

/// E5: a variable defined inside a loop may evaluate a different number
/// of times than its single observed use suggests.
#[test]
fn loop_scoped_definition_is_rejected() {
    let mut f = facts();
    f.symbols[0].def_scope = DefScope::Loop;
    assert_eq!(
        judge_edit(&f, &inline_plan()),
        Err(EditRejection::NonTopLevelDefinition {
            symbol: "total".to_owned(),
            scope: DefScope::Loop,
        })
    );
}

/// E5: `input!` is one up-front block; interleaved read/write cannot be
/// expressed.
#[test]
fn interleaved_io_blocks_proconio_swap() {
    let mut f = facts();
    f.interleaved_io = true;
    assert_eq!(
        judge_edit(&f, &swap_plan(IoStyle::Proconio, false)),
        Err(EditRejection::InterleavedIo)
    );
}

/// E5: `line` style is refused when the schema declares no line
/// structure — structure is never inferred.
#[test]
fn line_swap_on_flat_schema_is_rejected() {
    assert_eq!(
        judge_edit(&facts(), &swap_plan(IoStyle::Line, false)),
        Err(EditRejection::MissingLineStructure)
    );
}

/// E5: whitespace-bearing (line-semantic) tokens cannot be consumed by
/// whitespace-separator styles.
#[test]
fn whitespace_tokens_block_token_swap() {
    let mut f = facts();
    f.needs_line_tokens = true;
    f.style = IoStyle::Line;
    assert_eq!(
        judge_edit(&f, &swap_plan(IoStyle::Token, false)),
        Err(EditRejection::WhitespaceTokenConflict)
    );
    assert_eq!(
        judge_edit(&f, &swap_plan(IoStyle::Scanner, false)),
        Err(EditRejection::WhitespaceTokenConflict)
    );
}

/// E5: the file's observed consumption order must match the schema's.
#[test]
fn reordered_consumption_is_rejected() {
    let mut f = facts();
    f.consume_order = vec!["A_i".to_owned(), "N".to_owned()];
    assert_eq!(
        judge_edit(&f, &swap_plan(IoStyle::Scanner, false)),
        Err(EditRejection::ConsumptionOrderMismatch {
            expected: vec!["N".to_owned(), "A_i".to_owned()],
            actual: vec!["A_i".to_owned(), "N".to_owned()],
        })
    );
}

/// E5: inlining is only for output (`println!`) arguments.
#[test]
fn non_output_use_is_rejected() {
    let mut f = facts();
    f.symbols[0].used_as_output_arg = false;
    assert_eq!(
        judge_edit(&f, &inline_plan()),
        Err(EditRejection::NotOutputArgument {
            symbol: "total".to_owned(),
        })
    );
}

/// Unknown symbol and zero-use edge cases.
#[test]
fn unknown_symbol_and_zero_uses_are_rejected() {
    let mut plan = inline_plan();
    plan.kind = EditKind::InlineOutputVar {
        symbol: "missing".to_owned(),
    };
    assert_eq!(
        judge_edit(&facts(), &plan),
        Err(EditRejection::UnknownSymbol("missing".to_owned()))
    );

    let mut f = facts();
    f.symbols[0].uses = 0;
    assert!(matches!(
        judge_edit(&f, &inline_plan()),
        Err(EditRejection::MultipleUse { uses: 0, .. })
    ));
}
