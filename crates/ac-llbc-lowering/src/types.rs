//! Type-level lowering: LLBC `Ty` payloads → [`Type`], `ConstantExpr`
//! payloads → [`ConstValue`]/[`Pattern`], and `Name` path rendering.
//!
//! All functions take the reconstructed [`DedupTables`] and the
//! [`TranslatedCrate`] explicitly so they stay free of `Lowering`'s mutable
//! state; `misses` counts unresolved dedup back-references.

use ac_frontend::{ConstValue, FloatTy, IntLiteral, IntTy, Pattern, Type};
use ac_llbc::{Name, TranslatedCrate};
use serde_json::Value;

use crate::dedup::{self, DedupTables};

/// Maximum recursion depth for type conversion; deeper types degrade to
/// [`Type::Opaque`] instead of risking unbounded recursion on cyclic input.
const MAX_TY_DEPTH: u32 = 64;

/// Render an LLBC [`Name`] (a `Vec<PathElem>` of raw JSON) to a display
/// path such as `"my_crate::foo::bar"`.
///
/// `Ident` elements contribute their string; `Builtin` elements contribute a
/// readable builtin name; `Impl`, `Instantiated`, and `Target` elements are
/// structural and skipped. Monomorphized items therefore render as their
/// generic def path — intentional, since we do not specialize.
pub(crate) fn render_name(name: &Name) -> String {
    render_name_elems(&name.0)
}

/// Render a raw JSON path-element list (the `item_meta.name` shape of
/// declarations `ac-llbc` keeps as raw JSON, e.g. `trait_decls`) to a
/// display path. Same rules as [`render_name`].
pub(crate) fn render_name_elems(elems: &[Value]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for elem in elems {
        if let Some(part) = render_path_elem(elem) {
            parts.push(part);
        }
    }
    if parts.is_empty() {
        "<unnamed>".to_owned()
    } else {
        parts.join("::")
    }
}

fn render_path_elem(elem: &Value) -> Option<String> {
    let Value::Object(map) = elem else {
        return None;
    };
    if map.len() != 1 {
        return None;
    }
    let (key, payload) = map.iter().next()?;
    match key.as_str() {
        "Ident" => payload
            .as_array()
            .and_then(|pair| pair.first())
            .and_then(Value::as_str)
            .map(str::to_owned),
        "Builtin" => {
            // Builtin(PathElem-ish, Disambiguator): payload is [elem, _].
            let inner = payload.as_array()?.first()?;
            render_builtin_elem(inner)
        }
        // Impl / Instantiated / Target carry no user-visible path segment.
        _ => None,
    }
}

fn render_builtin_elem(elem: &Value) -> Option<String> {
    let Value::Object(map) = elem else {
        // Unit variants of BuiltinPathElem serialize as bare strings.
        return elem.as_str().map(str::to_owned);
    };
    if map.len() != 1 {
        return None;
    }
    let (key, payload) = map.iter().next()?;
    match key.as_str() {
        "Tuple" => Some(match payload.as_u64() {
            Some(0) => "()".to_owned(),
            Some(n) => format!("tuple{n}"),
            None => "tuple".to_owned(),
        }),
        other => Some(other.to_owned()),
    }
}

/// Resolve a `Dedup<Ty>` (typed) to its `TyKind` JSON payload.
pub(crate) fn ty_dedup_payload<'c>(
    tables: &'c DedupTables<'c>,
    d: &'c ac_llbc::Dedup<ac_llbc::Ty>,
) -> Option<&'c Value> {
    match d {
        ac_llbc::Dedup::Value(_, t) | ac_llbc::Dedup::Untagged(t) => Some(&t.0),
        ac_llbc::Dedup::Deduplicated(id) => tables.ty.get(id).copied(),
    }
}

/// Resolve a possibly-dedup-shaped `Ty` JSON node to its `TyKind` payload.
/// Non-dedup input is assumed to already be a `TyKind` payload (untagged
/// contexts serialize `Ty` without a wrapper).
pub(crate) fn ty_at<'c>(tables: &'c DedupTables<'c>, v: &'c Value) -> Option<&'c Value> {
    if dedup::is_dedup_shaped(v) {
        dedup::resolve_dedup(&tables.ty, v)
    } else {
        Some(v)
    }
}

/// Convert a `TyKind` JSON payload to [`Type`].
///
/// `ty` may be dedup-shaped; nested type references inside the payload are
/// resolved through `tables`. Unresolvable or unrepresentable types degrade
/// to [`Type::Opaque`] with a descriptive tag; `misses` is incremented for
/// each failed dedup back-reference.
pub(crate) fn ty_to_type(
    tables: &DedupTables<'_>,
    krate: &TranslatedCrate,
    ty: &Value,
    misses: &mut usize,
) -> Type {
    ty_to_type_depth(tables, krate, ty, misses, 0)
}

fn ty_to_type_depth(
    tables: &DedupTables<'_>,
    krate: &TranslatedCrate,
    ty: &Value,
    misses: &mut usize,
    depth: u32,
) -> Type {
    if depth > MAX_TY_DEPTH {
        return Type::Opaque("llbc: type recursion limit".to_owned());
    }
    let Some(kind) = ty_at(tables, ty) else {
        *misses += 1;
        return Type::Opaque("llbc: unresolved dedup".to_owned());
    };
    match kind {
        Value::String(s) if s == "Never" => Type::Never,
        Value::Object(map) if map.len() == 1 => {
            let (key, payload) = map.iter().next().expect("len checked");
            match key.as_str() {
                "Scalar" => scalar_ty(payload),
                "Array" => array_ty(tables, krate, payload, misses, depth),
                "Slice" => slice_ty(tables, krate, payload, misses, depth),
                "Adt" => adt_ty(tables, krate, payload, misses, depth),
                "Ref" => ref_ty(tables, krate, payload, misses, depth),
                "RawPtr" => Type::Opaque("llbc: raw pointer".to_owned()),
                "FnDef" => fn_def_ty(tables, krate, payload, misses, depth),
                "FnPtr" => fn_ptr_ty(tables, krate, payload, misses, depth),
                "DynTrait" => Type::Opaque("llbc: dyn trait".to_owned()),
                "Pattern" => pattern_ty(tables, krate, payload, misses, depth),
                "TypeVar" => Type::Opaque("llbc: type parameter".to_owned()),
                "TraitType" => Type::Opaque("llbc: associated type".to_owned()),
                "PtrMetadata" => ptr_metadata_ty(tables, krate, payload, misses, depth),
                "Error" => Type::Opaque(format!(
                    "llbc: type error {}",
                    payload.as_str().unwrap_or("<unknown>")
                )),
                other => Type::Opaque(format!("llbc: unhandled TyKind::{other}")),
            }
        }
        _ => Type::Opaque("llbc: malformed TyKind".to_owned()),
    }
}

fn scalar_ty(payload: &Value) -> Type {
    let Value::Object(map) = payload else {
        return Type::Opaque("llbc: malformed Scalar".to_owned());
    };
    if map.len() != 1 {
        return Type::Opaque("llbc: malformed Scalar".to_owned());
    }
    let (key, inner) = map.iter().next().expect("len checked");
    match key.as_str() {
        "Integer" => integer_ty(inner),
        "Float" => match inner.as_str() {
            Some("F32") => Type::Float(FloatTy::F32),
            Some("F64") => Type::Float(FloatTy::F64),
            _ => Type::Opaque("llbc: unsupported float type".to_owned()),
        },
        "Bool" => Type::Bool,
        "Char" => Type::Char,
        other => Type::Opaque(format!("llbc: unhandled Scalar::{other}")),
    }
}

fn integer_ty(payload: &Value) -> Type {
    let Value::Object(map) = payload else {
        return Type::Opaque("llbc: malformed Integer".to_owned());
    };
    if map.len() != 1 {
        return Type::Opaque("llbc: malformed Integer".to_owned());
    }
    let (key, name) = map.iter().next().expect("len checked");
    let Some(name) = name.as_str() else {
        return Type::Opaque("llbc: malformed Integer".to_owned());
    };
    let ty = match (key.as_str(), name) {
        ("Signed", "Isize") => IntTy::Isize,
        ("Signed", "I8") => IntTy::I8,
        ("Signed", "I16") => IntTy::I16,
        ("Signed", "I32") => IntTy::I32,
        ("Signed", "I64") => IntTy::I64,
        ("Signed", "I128") => IntTy::I128,
        ("Unsigned", "Usize") => IntTy::Usize,
        ("Unsigned", "U8") => IntTy::U8,
        ("Unsigned", "U16") => IntTy::U16,
        ("Unsigned", "U32") => IntTy::U32,
        ("Unsigned", "U64") => IntTy::U64,
        ("Unsigned", "U128") => IntTy::U128,
        _ => return Type::Opaque(format!("llbc: unhandled integer {key}::{name}")),
    };
    Type::Int(ty)
}

/// `{"Array":[ty, count, trait_ref?]}` — count is a `ConstantExpr`.
fn array_ty(
    tables: &DedupTables<'_>,
    krate: &TranslatedCrate,
    payload: &Value,
    misses: &mut usize,
    depth: u32,
) -> Type {
    let Some(items) = payload.as_array() else {
        return Type::Opaque("llbc: malformed Array".to_owned());
    };
    let element = items.first().map_or(
        Type::Opaque("llbc: missing array element".to_owned()),
        |ty| ty_to_type_depth(tables, krate, ty, misses, depth + 1),
    );
    let len = items.get(1).and_then(|c| const_usize(tables, krate, c));
    Type::Array {
        element: Box::new(element),
        len,
    }
}

/// `{"Slice":[ty, trait_ref?]}`.
fn slice_ty(
    tables: &DedupTables<'_>,
    krate: &TranslatedCrate,
    payload: &Value,
    misses: &mut usize,
    depth: u32,
) -> Type {
    let Some(ty) = payload.as_array().and_then(|a| a.first()) else {
        return Type::Opaque("llbc: malformed Slice".to_owned());
    };
    Type::Slice {
        element: Box::new(ty_to_type_depth(tables, krate, ty, misses, depth + 1)),
    }
}

/// `{"Adt":{"id":N,"generics":{..},"builtin":..}}`.
fn adt_ty(
    tables: &DedupTables<'_>,
    krate: &TranslatedCrate,
    payload: &Value,
    misses: &mut usize,
    depth: u32,
) -> Type {
    let Value::Object(map) = payload else {
        return Type::Opaque("llbc: malformed Adt".to_owned());
    };
    let Some(id) = map.get("id").and_then(Value::as_u64) else {
        return Type::Opaque("llbc: Adt without id".to_owned());
    };
    let generics = map.get("generics");
    let builtin = map.get("builtin").and_then(Value::as_str);
    let args: Vec<Type> = generics
        .and_then(|g| g.get("types"))
        .and_then(Value::as_array)
        .map(|types| {
            types
                .iter()
                .map(|ty| ty_to_type_depth(tables, krate, ty, misses, depth + 1))
                .collect()
        })
        .unwrap_or_default();
    match builtin {
        // `()` is `Adt` builtin `Tuple` with no generic arguments.
        Some("Tuple") if args.is_empty() => Type::Unit,
        Some("Tuple") => Type::Tuple(args),
        Some("Str") => Type::Str,
        Some("Box") => Type::Adt {
            path: "alloc::boxed::Box".to_owned(),
            args,
        },
        _ => {
            let path = krate.type_decl(id).map_or_else(
                || format!("<llbc type {id}>"),
                |decl| render_name(&decl.item_meta.name),
            );
            Type::Adt { path, args }
        }
    }
}

/// `{"Ref":[region, ty, "Mut"|"Shared"]}` — region is erased.
fn ref_ty(
    tables: &DedupTables<'_>,
    krate: &TranslatedCrate,
    payload: &Value,
    misses: &mut usize,
    depth: u32,
) -> Type {
    let Some(items) = payload.as_array() else {
        return Type::Opaque("llbc: malformed Ref".to_owned());
    };
    let Some(ty) = items.get(1) else {
        return Type::Opaque("llbc: malformed Ref".to_owned());
    };
    let mutable = items.get(2).and_then(Value::as_str) == Some("Mut");
    Type::Ref {
        mutable,
        pointee: Box::new(ty_to_type_depth(tables, krate, ty, misses, depth + 1)),
    }
}

/// `{"FnPtr": RegionBinder<FunSig>}` → `Type::Function`.
fn fn_ptr_ty(
    tables: &DedupTables<'_>,
    krate: &TranslatedCrate,
    payload: &Value,
    misses: &mut usize,
    depth: u32,
) -> Type {
    let sig = payload.get("skip_binder").unwrap_or(payload);
    fun_sig_type(tables, krate, sig, misses, depth + 1)
}

/// `{"FnDef": RegionBinder<FnPtr>}` — a zero-sized function item; model as
/// its function-pointer signature type.
fn fn_def_ty(
    tables: &DedupTables<'_>,
    krate: &TranslatedCrate,
    payload: &Value,
    misses: &mut usize,
    depth: u32,
) -> Type {
    let binder = payload.get("skip_binder").unwrap_or(payload);
    let fn_ptr = binder.get("skip_binder").unwrap_or(binder);
    // FnPtr.kind is Fun(FunDeclId) or Trait(..); the signature lives on the
    // FunDecl for `Fun`, on generics for trait methods (unresolved).
    if let Some(id) = fn_ptr
        .get("kind")
        .and_then(|k| k.get("Fun"))
        .and_then(Value::as_u64)
    {
        if let Some(decl) = krate.fun_decl(id) {
            return Type::Function {
                params: decl
                    .signature
                    .inputs
                    .iter()
                    .filter_map(|d| ty_dedup_payload(tables, d))
                    .map(|ty| ty_to_type_depth(tables, krate, ty, misses, depth + 1))
                    .collect(),
                ret: Box::new(ty_dedup_payload(tables, &decl.signature.output).map_or(
                    Type::Opaque("llbc: unresolved return ty".to_owned()),
                    |ty| ty_to_type_depth(tables, krate, ty, misses, depth + 1),
                )),
            };
        }
    }
    Type::Opaque("llbc: fn def".to_owned())
}

fn fun_sig_type(
    tables: &DedupTables<'_>,
    krate: &TranslatedCrate,
    sig: &Value,
    misses: &mut usize,
    depth: u32,
) -> Type {
    let params = sig
        .get("inputs")
        .and_then(Value::as_array)
        .map(|inputs| {
            inputs
                .iter()
                .filter_map(|d| ty_at(tables, d))
                .map(|ty| ty_to_type_depth(tables, krate, ty, misses, depth + 1))
                .collect()
        })
        .unwrap_or_default();
    let ret = sig.get("output").and_then(|d| ty_at(tables, d)).map_or(
        Type::Opaque("llbc: unresolved return ty".to_owned()),
        |ty| ty_to_type_depth(tables, krate, ty, misses, depth + 1),
    );
    Type::Function {
        params,
        ret: Box::new(ret),
    }
}

/// `{"Pattern":[ty, _]}` — transparent wrapper.
fn pattern_ty(
    tables: &DedupTables<'_>,
    krate: &TranslatedCrate,
    payload: &Value,
    misses: &mut usize,
    depth: u32,
) -> Type {
    payload
        .as_array()
        .and_then(|a| a.first())
        .map_or(Type::Opaque("llbc: malformed Pattern".to_owned()), |ty| {
            ty_to_type_depth(tables, krate, ty, misses, depth + 1)
        })
}

/// `{"PtrMetadata": ty}`.
fn ptr_metadata_ty(
    tables: &DedupTables<'_>,
    krate: &TranslatedCrate,
    payload: &Value,
    misses: &mut usize,
    depth: u32,
) -> Type {
    ty_to_type_depth(tables, krate, payload, misses, depth + 1)
}

/// Extract a `usize` from a `ConstantExpr` payload (dedup-shaped) when it
/// is an integer literal of type `usize`/`u64`/etc. Used for array lengths.
pub(crate) fn const_usize(
    tables: &DedupTables<'_>,
    _krate: &TranslatedCrate,
    v: &Value,
) -> Option<u64> {
    let payload = resolve_constexpr(tables, v)?;
    let items = payload.as_array()?;
    let kind = items.first()?;
    let int = kind.get("Integer")?;
    // IntegerValue::Unsigned(UIntTy, u128-as-string) | Signed(IntTy, i128-as-str)
    let (is_unsigned, value_str) = match int {
        Value::Object(map) if map.len() == 1 => {
            let (k, pair) = map.iter().next()?;
            let arr = pair.as_array()?;
            let num = arr.get(1)?.as_str()?;
            (k == "Unsigned", num)
        }
        _ => return None,
    };
    let parsed = if is_unsigned {
        value_str.parse::<u128>().ok()?
    } else {
        let n = value_str.parse::<i128>().ok()?;
        u128::try_from(n).ok()?
    };
    u64::try_from(parsed).ok()
}

/// Resolve a dedup-shaped `ConstantExpr` JSON node to its
/// `(ConstantExprKind, Ty)` payload.
pub(crate) fn resolve_constexpr<'c>(
    tables: &'c DedupTables<'c>,
    v: &'c Value,
) -> Option<&'c Value> {
    dedup::resolve_dedup(&tables.constant_expr, v)
}

/// Convert a `ConstantExpr` payload (`[kind, ty]`) to [`ConstValue`].
/// Returns `None` for constant kinds with no IR constant representation;
/// callers emit [`ac_frontend::InstrKind::Opaque`] instead.
pub(crate) fn const_expr_to_value(payload: &Value) -> Option<ConstValue> {
    let items = payload.as_array()?;
    let kind = items.first()?;
    let Value::Object(map) = kind else {
        return None;
    };
    if map.len() != 1 {
        return None;
    }
    let (key, inner) = map.iter().next()?;
    match key.as_str() {
        "Bool" => inner.as_bool().map(ConstValue::Bool),
        "Integer" => integer_const(inner),
        "Char" => inner
            .as_str()
            .and_then(|s| {
                let mut chars = s.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => Some(c),
                    _ => None,
                }
            })
            .map(ConstValue::Char),
        "Float" => float_const(inner),
        "Str" => inner.as_str().map(|s| ConstValue::Str(s.to_owned())),
        "Adt" => {
            // Unit-like aggregate constants (e.g. `()`): `Adt(variant, [])`.
            let fields_empty = inner
                .as_array()
                .and_then(|a| a.get(1))
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty);
            if fields_empty {
                Some(ConstValue::Unit)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn integer_const(payload: &Value) -> Option<ConstValue> {
    let Value::Object(map) = payload else {
        return None;
    };
    if map.len() != 1 {
        return None;
    }
    let (signedness, pair) = map.iter().next()?;
    let arr = pair.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    let ty_name = arr.first()?.as_str()?;
    let value = arr.get(1)?.as_str()?;
    let literal = IntLiteral::new(value).ok()?;
    let ty = match (signedness.as_str(), ty_name) {
        ("Signed", "Isize") => IntTy::Isize,
        ("Signed", "I8") => IntTy::I8,
        ("Signed", "I16") => IntTy::I16,
        ("Signed", "I32") => IntTy::I32,
        ("Signed", "I64") => IntTy::I64,
        ("Signed", "I128") => IntTy::I128,
        ("Unsigned", "Usize") => IntTy::Usize,
        ("Unsigned", "U8") => IntTy::U8,
        ("Unsigned", "U16") => IntTy::U16,
        ("Unsigned", "U32") => IntTy::U32,
        ("Unsigned", "U64") => IntTy::U64,
        ("Unsigned", "U128") => IntTy::U128,
        _ => return None,
    };
    Some(ConstValue::Int { ty, value: literal })
}

fn float_const(payload: &Value) -> Option<ConstValue> {
    let Value::Object(map) = payload else {
        return None;
    };
    let value_str = map.get("value")?.as_str()?;
    let value: f64 = value_str.parse().ok()?;
    let ty = match map.get("ty").and_then(Value::as_str) {
        Some("F32") => FloatTy::F32,
        Some("F64") => FloatTy::F64,
        _ => return None,
    };
    Some(ConstValue::Float { ty, value })
}

/// Whether `ty` contains any [`Type::Opaque`] node.
///
/// Used to keep trait-impl matching honest: an impl whose self/trait
/// arguments still contain opaque placeholders (generic parameters,
/// unresolved dedup references) cannot be proven equal to a concrete
/// call-site instantiation, so it must not resolve the dispatch.
pub(crate) fn type_has_opaque(ty: &Type) -> bool {
    match ty {
        Type::Opaque(_) => true,
        Type::Ref { pointee, .. } => type_has_opaque(pointee),
        Type::Slice { element } | Type::Array { element, .. } => type_has_opaque(element),
        Type::Tuple(items) => items.iter().any(type_has_opaque),
        Type::Adt { args, .. } => args.iter().any(type_has_opaque),
        Type::Function { params, ret } => {
            params.iter().any(type_has_opaque) || type_has_opaque(ret)
        }
        _ => false,
    }
}

/// Convert a `ConstantExpr` (dedup-shaped JSON) used as a `Switch` pattern
/// to a [`Pattern`]. Non-scalar constants become [`Pattern::Opaque`].
pub(crate) fn const_expr_to_pattern(
    tables: &DedupTables<'_>,
    v: &Value,
    misses: &mut usize,
) -> Pattern {
    let Some(payload) = resolve_constexpr(tables, v) else {
        *misses += 1;
        return Pattern::Opaque {
            description: "llbc: unresolved constant".to_owned(),
        };
    };
    if let Some(value) = const_expr_to_value(payload) {
        Pattern::Const(value)
    } else {
        let kind = payload
            .as_array()
            .and_then(|a| a.first())
            .and_then(|k| k.as_object())
            .and_then(|m| m.keys().next().cloned())
            .unwrap_or_else(|| "unknown".to_owned());
        Pattern::Opaque {
            description: format!("llbc constant {kind}"),
        }
    }
}
