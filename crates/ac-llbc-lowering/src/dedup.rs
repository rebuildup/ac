//! `SerDedup` table reconstruction.
//!
//! Charon serializes hash-consed values (`Ty`, `ConstantExpr`,
//! `SerializedSpan`, `TraitRef`, `SizeExpr`, `InhabitedPredicate`) through
//! `charon::utils::dedup::SerDedup`, producing `{"Value":[id,payload]}` for
//! first occurrences, `{"Deduplicated":id}` back-references, and
//! `{"Untagged":payload}` when no dedup state is active. Ids are allocated
//! per Rust type in first-seen order, so a numeric id in the `Ty` table and
//! the same id in the `ConstantExpr` table refer to unrelated values.
//!
//! `ac-llbc` preserves the wire shape; this module replays the raw JSON
//! document once and classifies every `{"Value":[id,payload]}` node by the
//! *shape* of its payload into the per-type tables the lowering needs
//! (`Ty`, `ConstantExpr`, `SerializedSpan`). Other hash-consed kinds are
//! recognized only to avoid mis-bucketing; their tables are not needed
//! because they never appear at positions the lowering resolves.
//!
//! Payload-shape classification (Charon 0.1.331):
//!
//! | Rust type            | Payload shape                                        |
//! |----------------------|------------------------------------------------------|
//! | `Ty`                 | `TyKind`: object with a single `TyKind` variant key, or `"Never"` |
//! | `ConstantExpr`       | `(ConstantExprKind, Ty)` tuple: 2-element array      |
//! | `SerializedSpan`     | `{data, generated_from_span}` object                 |
//! | `TraitRef`           | `{kind, trait_decl_ref}` object                      |
//! | `SizeExpr`           | `SizeExprKind` object (not stored)                   |
//! | `InhabitedPredicate` | `InhabitedPredicateKind` object or `"True"`/`"False"` (not stored) |
//!
//! Coverage note: the scan is generic over the whole raw document, so it
//! also sees dedup nodes inside payloads that `ac-llbc` keeps as raw JSON
//! (`global_decls`, `trait_decls`, `trait_impls`, unstructured bodies,
//! layouts). Those regions are visited for *collection* purposes even
//! though the typed lowering never interprets them — first-seen entries
//! there still land in the tables, keeping `Deduplicated` resolution
//! correct.

use std::collections::{BTreeMap, HashMap};

use ac_llbc::{
    AttrInfo, Block, Body, Dedup, ExprBody, File, FunDecl, FunSig, GenericParams, ItemMeta,
    KnownStatementKind, Llbc, Local, SerializedSpan, Statement, StatementKind, TranslatedCrate, Ty,
    TypeDecl,
};
use serde_json::Value;

/// Which per-type dedup table a `{"Value":[id,payload]}` node belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DedupKind {
    /// `Dedup<Ty>` payloads: `TyKind` objects or `"Never"`.
    Ty,
    /// `Dedup<ConstantExpr>` payloads: `(ConstantExprKind, Ty)` tuples.
    ConstantExpr,
    /// `Dedup<SerializedSpan>` payloads: `{data, generated_from_span}`.
    Span,
    /// `Dedup<TraitRef>` payloads: `{kind, trait_decl_ref}`.
    TraitRef,
}

/// Reconstructed first-seen tables, keyed by dedup id.
///
/// Payloads are stored by reference into the [`Llbc`] document (or the
/// raw JSON tree for the test-only [`DedupTables::collect`]) — cloning
/// every first-seen payload `Value` dominated lowering time on
/// multi-MB `.llbc` documents. `span` stays owned: typed
/// `Dedup<SerializedSpan>` payloads are re-serialized to JSON during
/// collection, and raw-region span payloads are small enough that a
/// clone is cheap.
#[derive(Debug, Default)]
pub(crate) struct DedupTables<'a> {
    /// `Dedup<Ty>` id → `TyKind` JSON payload.
    pub(crate) ty: HashMap<u64, &'a Value>,
    /// `Dedup<ConstantExpr>` id → `(kind, ty)` JSON payload.
    pub(crate) constant_expr: HashMap<u64, &'a Value>,
    /// `Dedup<SerializedSpan>` id → span JSON payload.
    pub(crate) span: HashMap<u64, Value>,
    /// `Dedup<TraitRef>` id → `{kind, trait_decl_ref}` JSON payload.
    ///
    /// `FnPtrKind::Trait` call targets carry their trait reference
    /// through this table; without it every trait-method call site
    /// (`AsRef::as_ref`, `Iterator::next`, …) would lose the callee
    /// identity to a bare dynamic call.
    pub(crate) trait_ref: HashMap<u64, &'a Value>,
}

impl<'a> DedupTables<'a> {
    /// Scan `raw` (the whole `.llbc` JSON document) and collect all
    /// first-seen dedup entries.
    ///
    /// Test-only: production lowering uses [`Self::collect_llbc`], which
    /// avoids materializing the raw document. This remains as the
    /// reference implementation the equivalence test compares against.
    #[cfg(test)]
    pub(crate) fn collect(raw: &'a Value) -> Self {
        let mut tables = Self::default();
        visit(raw, &mut tables);
        tables
    }

    /// Rebuild the tables from the typed [`Llbc`] document.
    ///
    /// Equivalent to [`Self::collect`] on the raw JSON tree, but avoids a
    /// second full-document `serde_json::Value` parse: typed `Dedup`
    /// fields contribute their first-seen payloads directly, and every
    /// `serde_json::Value` region (`extra` maps, `src`, unstructured
    /// bodies, layouts, ...) is scanned with the same [`visit`] shape
    /// classifier. `ac-llbc` preserves the wire shape everywhere dedup
    /// nodes can appear, so the union covers the whole document.
    ///
    /// Table equality with [`Self::collect`] is pinned by the
    /// `dedup_tables_match_raw_scan` contract test over the `.llbc`
    /// fixtures.
    pub(crate) fn collect_llbc(llbc: &'a Llbc) -> Self {
        let mut tables = Self::default();
        visit_llbc(llbc, &mut tables);
        tables
    }

    fn insert(&mut self, kind: DedupKind, id: u64, payload: &'a Value) {
        match kind {
            DedupKind::Ty => {
                self.ty.entry(id).or_insert(payload);
            }
            DedupKind::ConstantExpr => {
                self.constant_expr.entry(id).or_insert(payload);
            }
            DedupKind::Span => {
                self.span.entry(id).or_insert_with(|| payload.clone());
            }
            DedupKind::TraitRef => {
                self.trait_ref.entry(id).or_insert(payload);
            }
        }
    }
}

/// `TyKind` variant names that appear as the single key of a Ty payload
/// object (Charon `ty_kind.rs`; `Never` is a bare string, handled
/// separately).
const TY_KIND_KEYS: &[&str] = &[
    "Scalar",
    "Array",
    "Slice",
    "Adt",
    "Ref",
    "RawPtr",
    "FnDef",
    "FnPtr",
    "DynTrait",
    "Pattern",
    "TypeVar",
    "TraitType",
    "PtrMetadata",
    "Error",
];

// `SizeExprKind`/`InhabitedPredicateKind` payloads never collide with
// `TY_KIND_KEYS` and are never bare 2-arrays or span objects, so they
// need no explicit denylist: `classify` returns `None` for them by
// construction.

/// Classify a `SerDedup` payload into the table it belongs to, or `None`
/// for hash-consed kinds the lowering does not resolve.
fn classify(payload: &Value) -> Option<DedupKind> {
    match payload {
        // `TyKind::Never` is the only bare-string TyKind; `"True"`/`"False"`
        // are InhabitedPredicate unit variants — both are ignored unless
        // exactly `"Never"`.
        Value::String(s) => (s == "Never").then_some(DedupKind::Ty),
        // `ConstantExpr` is the only hash-consed `(K, Ty)` tuple: a
        // two-element array whose second element is itself dedup-shaped.
        // A TyKind payload is never a bare array (enum variants serialize
        // as objects or `"Never"`).
        Value::Array(items) if items.len() == 2 => Some(DedupKind::ConstantExpr),
        Value::Object(map) => {
            // `SerializedSpan` = `{data, generated_from_span}`.
            if map.len() == 2 {
                if map.contains_key("data") && map.contains_key("generated_from_span") {
                    return Some(DedupKind::Span);
                }
                // `TraitRefContents` = `{kind, trait_decl_ref}` — the only
                // hash-consed payload with this exact two-field shape.
                if map.contains_key("trait_decl_ref") {
                    return Some(DedupKind::TraitRef);
                }
                return None;
            }
            if map.len() != 1 {
                // `SizeExprKind`/`InhabitedPredicateKind` and other
                // multi-field payloads: not needed, not mis-bucketed.
                return None;
            }
            let key = map.keys().next()?.as_str();
            // The five hash-consed Charon types have mutually exclusive
            // payload shapes (see module docs), so a `TyKind` key
            // unambiguously means `Dedup<Ty>`; everything else
            // (`TraitRefContents`, `SizeExprKind`, `InhabitedPredicateKind`)
            // is recognized only to stay un-bucketed.
            TY_KIND_KEYS.contains(&key).then_some(DedupKind::Ty)
        }
        _ => None,
    }
}

/// Whether `v` has the `SerDedup` object shape (`Value`/`Deduplicated`/
/// `Untagged` as its only key). `{"Value":..}` must carry the `[id,
/// payload]` pair — other schemas (e.g. `SwitchScrutinee::Value`) also use
/// a `"Value"` key but with a non-array payload.
pub(crate) fn is_dedup_shaped(v: &Value) -> bool {
    let Value::Object(map) = v else { return false };
    if map.len() != 1 {
        return false;
    }
    if let Some(pair) = map.get("Value") {
        return pair.as_array().is_some_and(|a| a.len() == 2);
    }
    map.contains_key("Deduplicated") || map.contains_key("Untagged")
}

fn visit<'a>(v: &'a Value, tables: &mut DedupTables<'a>) {
    match v {
        Value::Object(map) => {
            if map.len() == 1 {
                if let Some(Value::Array(pair)) = map.get("Value") {
                    if pair.len() == 2 {
                        if let Some(id) = pair[0].as_u64() {
                            if let Some(kind) = classify(&pair[1]) {
                                // The id is explicit in the node, so table
                                // correctness does not depend on visit order —
                                // only on classifying the payload shape,
                                // which is unambiguous across the five
                                // hash-consed Charon types (see module docs).
                                tables.insert(kind, id, &pair[1]);
                            }
                        }
                        // Payloads nest further dedup nodes (e.g. a Ty's
                        // generic arguments).
                        visit(&pair[1], tables);
                        return;
                    }
                }
                if map.contains_key("Deduplicated") {
                    // Back-reference leaf; nothing to collect.
                    return;
                }
                if let Some(inner) = map.get("Untagged") {
                    // Stateless context: contents carry no dedup wrappers,
                    // but recursing is harmless and keeps the walk total.
                    visit(inner, tables);
                    return;
                }
            }
            for value in map.values() {
                visit(value, tables);
            }
        }
        Value::Array(items) => {
            for item in items {
                visit(item, tables);
            }
        }
        _ => {}
    }
}

/// Resolve a dedup-shaped raw JSON value (`{"Value":..}` /
/// `{"Deduplicated":..}` / `{"Untagged":..}`) to its payload `Value`.
///
/// `table` selects which reconstructed table `Deduplicated` ids index
/// into; inline `Value`/`Untagged` payloads are returned directly.
/// Returns `None` for non-dedup-shaped input or an unresolvable
/// back-reference.
pub(crate) fn resolve_dedup<'c, T: std::borrow::Borrow<Value>>(
    table: &'c HashMap<u64, T>,
    v: &'c Value,
) -> Option<&'c Value> {
    let Value::Object(map) = v else { return None };
    if map.len() != 1 {
        return None;
    }
    if let Some(Value::Array(pair)) = map.get("Value") {
        return (pair.len() == 2).then_some(&pair[1]);
    }
    if let Some(id) = map.get("Deduplicated").and_then(Value::as_u64) {
        return table.get(&id).map(std::borrow::Borrow::borrow);
    }
    map.get("Untagged")
}

// ---------------------------------------------------------------------------
// Typed-`Llbc` walk (`DedupTables::collect_llbc`)
//
// Mirrors the raw-document scan field by field. Every `serde_json::Value`
// position is passed to [`visit`]; typed `Dedup` fields emit their
// first-seen payload into the matching table and their payload `Value`
// is still scanned for nested dedup nodes. `#[serde(flatten)] extra`
// maps are covered through [`visit_extra`], so unmodeled keys cannot
// hide dedup entries.
// ---------------------------------------------------------------------------

fn visit_llbc<'a>(llbc: &'a Llbc, tables: &mut DedupTables<'a>) {
    visit_translated(&llbc.translated, tables);
    visit_extra(&llbc.extra, tables);
}

fn visit_translated<'a>(c: &'a TranslatedCrate, tables: &mut DedupTables<'a>) {
    visit_opt_value(c.preset.as_ref(), tables);
    visit(&c.target_information, tables);
    visit_runtime_checks(&c.runtime_checks, tables);
    for file in &c.files {
        visit_file(file, tables);
    }
    visit(&c.item_names, tables);
    visit(&c.assoc_item_names, tables);
    visit(&c.short_names, tables);
    for decl in c.type_decls.iter().flatten() {
        visit_type_decl(decl, tables);
    }
    for decl in c.fun_decls.iter().flatten() {
        visit_fun_decl(decl, tables);
    }
    for decl in c.global_decls.iter().flatten() {
        visit(decl, tables);
    }
    for decl in c.trait_decls.iter().flatten() {
        visit(decl, tables);
    }
    for decl in c.trait_impls.iter().flatten() {
        visit(decl, tables);
    }
    visit_opt_value(c.ordered_decls.as_ref(), tables);
    visit_extra(&c.extra, tables);
}

fn visit_runtime_checks<'a>(c: &'a ac_llbc::RuntimeChecks, tables: &mut DedupTables<'a>) {
    visit_extra(&c.extra, tables);
}

fn visit_file<'a>(file: &'a File, tables: &mut DedupTables<'a>) {
    visit_extra(&file.extra, tables);
}

fn visit_type_decl<'a>(decl: &'a TypeDecl, tables: &mut DedupTables<'a>) {
    visit_item_meta(&decl.item_meta, tables);
    visit_generic_params(&decl.generics, tables);
    visit_extra(&decl.extra, tables);
}

fn visit_fun_decl<'a>(decl: &'a FunDecl, tables: &mut DedupTables<'a>) {
    visit_item_meta(&decl.item_meta, tables);
    visit_generic_params(&decl.generics, tables);
    visit_fun_sig(&decl.signature, tables);
    visit(&decl.src, tables);
    visit_body(&decl.body, tables);
    visit_extra(&decl.extra, tables);
}

fn visit_fun_sig<'a>(sig: &'a FunSig, tables: &mut DedupTables<'a>) {
    visit(&sig.abi, tables);
    for input in &sig.inputs {
        visit_dedup_ty(input, tables);
    }
    visit_dedup_ty(&sig.output, tables);
    visit_extra(&sig.extra, tables);
}

fn visit_generic_params<'a>(params: &'a GenericParams, tables: &mut DedupTables<'a>) {
    for values in [
        &params.regions,
        &params.types,
        &params.const_generics,
        &params.trait_clauses,
        &params.outlives,
        &params.trait_type_constraints,
    ] {
        for value in values {
            visit(value, tables);
        }
    }
    visit_extra(&params.extra, tables);
}

fn visit_item_meta<'a>(meta: &'a ItemMeta, tables: &mut DedupTables<'a>) {
    for value in &meta.name.0 {
        visit(value, tables);
    }
    visit_dedup_span(&meta.span, tables);
    visit_attr_info(&meta.attr_info, tables);
    visit_opt_value(meta.lang_item.as_ref(), tables);
    visit_extra(&meta.extra, tables);
}

fn visit_attr_info<'a>(attr: &'a AttrInfo, tables: &mut DedupTables<'a>) {
    for value in &attr.attributes {
        visit(value, tables);
    }
    visit_opt_value(attr.inline.as_ref(), tables);
    visit_extra(&attr.extra, tables);
}

fn visit_body<'a>(body: &'a Body, tables: &mut DedupTables<'a>) {
    match body {
        Body::Structured(expr) => visit_expr_body(expr, tables),
        Body::Unstructured(value) | Body::TargetDispatch(value) | Body::Error(value) => {
            visit(value, tables);
        }
        Body::Extern { definition, .. } => visit(definition, tables),
        Body::Intrinsic { fallback, .. } => visit_opt_value(fallback.as_ref(), tables),
        Body::Opaque | Body::Missing => {}
    }
}

fn visit_expr_body<'a>(body: &'a ExprBody, tables: &mut DedupTables<'a>) {
    visit_dedup_span(&body.span, tables);
    for local in &body.locals.locals {
        visit_local(local, tables);
    }
    visit_block(&body.body, tables);
}

fn visit_local<'a>(local: &'a Local, tables: &mut DedupTables<'a>) {
    visit_dedup_span(&local.span, tables);
    visit_dedup_ty(&local.ty, tables);
    for value in &local.borrowck_constraints {
        visit(value, tables);
    }
    visit_opt_value(local.drop_flag_for.as_ref(), tables);
}

fn visit_block<'a>(block: &'a Block, tables: &mut DedupTables<'a>) {
    visit_dedup_span(&block.span, tables);
    for statement in &block.statements {
        visit_statement(statement, tables);
    }
}

fn visit_statement<'a>(statement: &'a Statement, tables: &mut DedupTables<'a>) {
    visit_dedup_span(&statement.span, tables);
    visit_statement_kind(&statement.kind, tables);
}

fn visit_statement_kind<'a>(kind: &'a StatementKind, tables: &mut DedupTables<'a>) {
    match kind {
        StatementKind::Known(known) => visit_known_statement_kind(known, tables),
        StatementKind::Unknown(value) => visit(value, tables),
    }
}

#[allow(clippy::too_many_lines)]
fn visit_known_statement_kind<'a>(kind: &'a KnownStatementKind, tables: &mut DedupTables<'a>) {
    match kind {
        KnownStatementKind::Assign(place, rvalue)
        | KnownStatementKind::UnwindTerminate(place, rvalue) => {
            visit(place, tables);
            visit(rvalue, tables);
        }
        KnownStatementKind::SetDiscriminant(place, _)
        | KnownStatementKind::PlaceMention(place)
        | KnownStatementKind::Borrowck(place) => visit(place, tables),
        KnownStatementKind::Drop {
            place,
            fn_ptr,
            kind: drop_kind,
            on_unwind,
        } => {
            visit(place, tables);
            visit(fn_ptr, tables);
            visit(drop_kind, tables);
            visit_block(on_unwind, tables);
        }
        KnownStatementKind::DropEmptyBox { place, on_unwind } => {
            visit(place, tables);
            visit_block(on_unwind, tables);
        }
        KnownStatementKind::Assert {
            assert,
            on_failure,
            on_unwind,
        } => {
            visit(assert, tables);
            visit(on_failure, tables);
            visit_block(on_unwind, tables);
        }
        KnownStatementKind::InlineAsm {
            asm,
            fallthrough,
            labels,
            on_unwind,
        } => {
            visit(asm, tables);
            if let Some(block) = fallthrough {
                visit_block(block, tables);
            }
            for block in labels {
                visit_block(block, tables);
            }
            visit_block(on_unwind, tables);
        }
        KnownStatementKind::Call {
            call,
            dest,
            on_unwind,
        } => {
            visit(call, tables);
            visit(dest, tables);
            visit_block(on_unwind, tables);
        }
        KnownStatementKind::Switch { data, branches } => {
            visit(data, tables);
            for block in branches {
                visit_block(block, tables);
            }
        }
        KnownStatementKind::Loop(block) => visit_block(block, tables),
        KnownStatementKind::Panic { call, on_unwind } => {
            visit(call, tables);
            visit_block(on_unwind, tables);
        }
        KnownStatementKind::StorageLive(_)
        | KnownStatementKind::StorageDead(_)
        | KnownStatementKind::Break(_)
        | KnownStatementKind::Continue(_)
        | KnownStatementKind::UnwindResume
        | KnownStatementKind::Return
        | KnownStatementKind::UndefinedBehavior
        | KnownStatementKind::Nop => {}
    }
}

/// `Dedup<Ty>` field walk: first-seen payloads land in the `ty` table and
/// the payload `Value` is still scanned for nested dedup nodes (e.g. a
/// `TyKind::Ref`'s inner type).
fn visit_dedup_ty<'a>(dedup: &'a Dedup<Ty>, tables: &mut DedupTables<'a>) {
    match dedup {
        Dedup::Value(id, Ty(payload)) => {
            tables.insert(DedupKind::Ty, *id, payload);
            visit(payload, tables);
        }
        Dedup::Untagged(Ty(payload)) => visit(payload, tables),
        Dedup::Deduplicated(_) => {}
    }
}

/// `Dedup<SerializedSpan>` field walk. `SerializedSpan` is fully typed
/// (no `Value` inside), so only first-seen payloads matter; they are
/// re-serialized to the JSON shape `span_from_json` consumes.
fn visit_dedup_span<'a>(dedup: &'a Dedup<SerializedSpan>, tables: &mut DedupTables<'a>) {
    if let Dedup::Value(id, span) = dedup {
        if let Ok(payload) = serde_json::to_value(span) {
            tables.span.entry(*id).or_insert(payload);
        }
    }
}

fn visit_opt_value<'a>(value: Option<&'a Value>, tables: &mut DedupTables<'a>) {
    if let Some(value) = value {
        visit(value, tables);
    }
}

fn visit_extra<'a>(extra: &'a BTreeMap<String, Value>, tables: &mut DedupTables<'a>) {
    for value in extra.values() {
        visit(value, tables);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_payload_shapes() {
        assert_eq!(
            classify(&serde_json::json!({"Scalar": {"Integer": {"Signed": "I64"}}})),
            Some(DedupKind::Ty)
        );
        assert_eq!(classify(&serde_json::json!("Never")), Some(DedupKind::Ty));
        assert_eq!(classify(&serde_json::json!("True")), None);
        assert_eq!(
            classify(&serde_json::json!([{"Bool": true}, {"Deduplicated": 3}])),
            Some(DedupKind::ConstantExpr)
        );
        assert_eq!(
            classify(&serde_json::json!({
                "data": {"file_id": 0, "beg": {"line": 1, "col": 0}, "end": {"line": 1, "col": 1}},
                "generated_from_span": null
            })),
            Some(DedupKind::Span)
        );
        assert_eq!(
            classify(&serde_json::json!({"Constant": {"Deduplicated": 0}})),
            None
        );
    }

    fn fixture_llbc_files() -> Vec<std::path::PathBuf> {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut dirs = vec![
            manifest.join("tests/fixtures"),
            manifest.join("../ac-llbc/tests/fixtures"),
            manifest.join("../ac-resource/tests/fixtures"),
        ];
        // `AC_LLBC_LOWERING_FIXTURE_DIRS` (colon-separated) adds corpus
        // `.llbc` caches for local equivalence checks beyond the
        // committed fixtures.
        if let Ok(extra) = std::env::var("AC_LLBC_LOWERING_FIXTURE_DIRS") {
            dirs.extend(extra.split(':').map(std::path::PathBuf::from));
        }
        let mut files = Vec::new();
        for dir in dirs {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().is_some_and(|ext| ext == "llbc") {
                        files.push(path);
                    }
                }
            }
        }
        files.sort();
        files
    }

    /// `collect_llbc` must produce exactly the tables `collect` builds
    /// from the raw JSON tree — this is the contract that lets
    /// `lower_str` drop the second full-document parse (#414).
    #[test]
    fn dedup_tables_match_raw_scan() {
        let files = fixture_llbc_files();
        assert!(!files.is_empty(), "no .llbc fixtures found");
        for path in files {
            let text = std::fs::read_to_string(&path).expect("read fixture");
            let llbc = ac_llbc::Llbc::from_json_str(&text)
                .unwrap_or_else(|err| panic!("{}: typed parse failed: {err}", path.display()));
            let raw = ac_llbc::value_from_json_str(&text)
                .unwrap_or_else(|err| panic!("{}: raw parse failed: {err}", path.display()));
            let expected = DedupTables::collect(&raw);
            let actual = DedupTables::collect_llbc(&llbc);
            assert_eq!(
                expected.ty,
                actual.ty,
                "{}: ty table mismatch",
                path.display()
            );
            assert_eq!(
                expected.constant_expr,
                actual.constant_expr,
                "{}: constant_expr table mismatch",
                path.display()
            );
            assert_eq!(
                expected.span,
                actual.span,
                "{}: span table mismatch",
                path.display()
            );
            assert_eq!(
                expected.trait_ref,
                actual.trait_ref,
                "{}: trait_ref table mismatch",
                path.display()
            );
        }
    }
}
