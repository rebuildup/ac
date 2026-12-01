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

use std::collections::HashMap;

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
#[derive(Debug, Default)]
pub(crate) struct DedupTables {
    /// `Dedup<Ty>` id → `TyKind` JSON payload.
    pub(crate) ty: HashMap<u64, Value>,
    /// `Dedup<ConstantExpr>` id → `(kind, ty)` JSON payload.
    pub(crate) constant_expr: HashMap<u64, Value>,
    /// `Dedup<SerializedSpan>` id → span JSON payload.
    pub(crate) span: HashMap<u64, Value>,
    /// `Dedup<TraitRef>` id → `{kind, trait_decl_ref}` JSON payload.
    ///
    /// `FnPtrKind::Trait` call targets carry their trait reference
    /// through this table; without it every trait-method call site
    /// (`AsRef::as_ref`, `Iterator::next`, …) would lose the callee
    /// identity to a bare dynamic call.
    pub(crate) trait_ref: HashMap<u64, Value>,
}

impl DedupTables {
    /// Scan `raw` (the whole `.llbc` JSON document) and collect all
    /// first-seen dedup entries.
    pub(crate) fn collect(raw: &Value) -> Self {
        let mut tables = Self::default();
        visit(raw, &mut tables);
        tables
    }

    fn insert(&mut self, kind: DedupKind, id: u64, payload: &Value) {
        let table = match kind {
            DedupKind::Ty => &mut self.ty,
            DedupKind::ConstantExpr => &mut self.constant_expr,
            DedupKind::Span => &mut self.span,
            DedupKind::TraitRef => &mut self.trait_ref,
        };
        table.entry(id).or_insert_with(|| payload.clone());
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

fn visit(v: &Value, tables: &mut DedupTables) {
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
pub(crate) fn resolve_dedup<'c>(table: &'c HashMap<u64, Value>, v: &'c Value) -> Option<&'c Value> {
    let Value::Object(map) = v else { return None };
    if map.len() != 1 {
        return None;
    }
    if let Some(Value::Array(pair)) = map.get("Value") {
        return (pair.len() == 2).then_some(&pair[1]);
    }
    if let Some(id) = map.get("Deduplicated").and_then(Value::as_u64) {
        return table.get(&id);
    }
    map.get("Untagged")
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
}
