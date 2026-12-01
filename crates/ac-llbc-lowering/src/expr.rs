//! Expression-level lowering: places, operands, rvalues, and calls.
//!
//! These are `impl FunctionLowerer` methods (the struct and statement-level
//! lowering live in [`crate::body`]); they translate the raw-JSON leaf
//! payloads of [`ac_llbc::KnownStatementKind`] into IR instructions.
//!
//! Unrepresentable constructs degrade to [`InstrKind::Opaque`] with an
//! `llbc.*` operation tag; opaque instructions always carry a non-empty
//! effect set (typically `{Unknown, ExternalEffect}`) per the IR contract.

use ac_frontend::{
    AggregateKind, BinaryOp, CallTarget, CastSemantics, ConstValue, Effect, EffectSet, FloatTy,
    InstrKind, IntSemantics, IntTy, LibraryRef, OpSemantics, OpaqueCall, OpaqueCost, OpaqueOp,
    OpaqueTermination, OverflowPolicy, Place, Projection, Type, UnaryOp, ValueClass, ValueId,
};
use serde_json::Value;

use crate::body::FunctionLowerer;
use crate::dedup;
use crate::types;

impl FunctionLowerer<'_, '_> {
    // ----- types / constants -----

    /// Convert a `Dedup<Ty>` (typed ac-llbc form) to [`Type`].
    pub(super) fn ty_of_dedup(&mut self, d: &ac_llbc::Dedup<ac_llbc::Ty>) -> Type {
        let Some(payload) = types::ty_dedup_payload(self.cx.tables, d) else {
            self.cx.stats.dedup_unresolved += 1;
            return Type::Opaque("llbc: unresolved dedup".to_owned());
        };
        self.ty_of_json(payload)
    }

    /// Convert a possibly-dedup-shaped `Ty` JSON node to [`Type`].
    pub(super) fn ty_of_json(&mut self, v: &Value) -> Type {
        let mut misses = 0usize;
        let ty = types::ty_to_type(self.cx.tables, &self.cx.llbc.translated, v, &mut misses);
        self.cx.stats.dedup_unresolved += misses;
        ty
    }

    /// Resolve a `ConstantExpr` operand JSON node (the dedup-shaped value
    /// inside `{"Const": ..}`) to `(ConstValue, Type)` when representable.
    fn const_value(&mut self, v: &Value) -> Option<(ConstValue, Type)> {
        let payload = types::resolve_constexpr(self.cx.tables, v)?;
        let items = payload.as_array()?;
        let ty_json = items.get(1)?;
        let ty = self.ty_of_json(ty_json);
        let value = types::const_expr_to_value(payload)?;
        Some((value, ty))
    }

    // ----- places -----

    /// Lower an LLBC `Place` JSON node to an IR [`Place`] rooted at the
    /// function's local-frame aggregate.
    ///
    /// Local `i` maps to `frame.field(i)`; `Projection` kinds map
    /// recursively (`Deref`→`Deref`, `Field`→`Field`, `Index`→`Index` with
    /// the offset operand lowered; `PtrMetadata`/`Subslice`/`Offset` have no
    /// IR equivalent and fail the whole place). `Global` places are
    /// unsupported.
    pub(super) fn lower_place(&mut self, v: &Value) -> Option<Place> {
        let kind = v.get("kind")?;
        self.place_kind(kind)
    }

    fn place_kind(&mut self, kind: &Value) -> Option<Place> {
        let Value::Object(map) = kind else {
            return None;
        };
        if map.len() != 1 {
            return None;
        }
        let (key, payload) = map.iter().next()?;
        match key.as_str() {
            "Local" => {
                let index = payload.as_u64()?;
                Some(Place {
                    root: self.frame,
                    projections: vec![Projection::Field(u32::try_from(index).ok()?)],
                })
            }
            "Projection" => {
                let pair = payload.as_array()?;
                if pair.len() != 2 {
                    return None;
                }
                let mut base = self.lower_place(&pair[0])?;
                let elem = self.projection_elem(&pair[1])?;
                base.projections.push(elem);
                Some(base)
            }
            // GlobalDeclRef-rooted places have no IR counterpart yet.
            _ => None,
        }
    }

    fn projection_elem(&mut self, elem: &Value) -> Option<Projection> {
        // Unit variants serialize as bare strings.
        if let Some(name) = elem.as_str() {
            return match name {
                "Deref" => Some(Projection::Deref),
                _ => None,
            };
        }
        let Value::Object(map) = elem else {
            return None;
        };
        if map.len() != 1 {
            return None;
        }
        let (key, payload) = map.iter().next()?;
        match key.as_str() {
            "Field" => {
                // Field(Option<VariantId>, FieldId) → [variant, field]
                let field = payload.as_array()?.get(1)?.as_u64()?;
                Some(Projection::Field(u32::try_from(field).ok()?))
            }
            "Index" => {
                // Index { offset: Operand, from_end: bool }
                let offset = payload.get("offset")?;
                let index = self.lower_operand(offset)?;
                Some(Projection::Index(index))
            }
            // Subslice / Offset / PtrMetadata have no IR projection equivalent.
            _ => None,
        }
    }

    /// The LLBC type of a place JSON node.
    pub(super) fn place_ty(&mut self, place: &Value) -> Type {
        place
            .get("ty")
            .map_or(Type::Opaque("llbc: missing place ty".to_owned()), |t| {
                self.ty_of_json(t)
            })
    }

    // ----- operands -----

    /// Lower an LLBC `Operand` JSON node to a value-producing instruction
    /// sequence ending in a [`ValueId`].
    ///
    /// `Move`/`Copy`/`Read` all lower to `InstrKind::Read` of the place (the
    /// IR does not distinguish move/copy — aliasing discipline is the
    /// frontend's job). `Const` lowers to `InstrKind::Const` when the
    /// `ConstantExpr` has an IR constant form, else `Opaque`.
    pub(super) fn lower_operand(&mut self, v: &Value) -> Option<ValueId> {
        let Value::Object(map) = v else { return None };
        if map.len() != 1 {
            return None;
        }
        let (key, payload) = map.iter().next()?;
        match key.as_str() {
            "Move" | "Read" => {
                let place_json = payload;
                let place = self.lower_place(place_json)?;
                let ty = self.place_ty(place_json);
                Some(self.emit_value(
                    InstrKind::Read { place },
                    ty.clone(),
                    class_for_type(&ty),
                    EffectSet::new(),
                ))
            }
            "Copy" => {
                // Copy(Place, TraitRef) → [place, _]
                let place_json = payload.as_array()?.first()?;
                let place = self.lower_place(place_json)?;
                let ty = self.place_ty(place_json);
                Some(self.emit_value(
                    InstrKind::Read { place },
                    ty.clone(),
                    class_for_type(&ty),
                    EffectSet::new(),
                ))
            }
            "Const" => Some(self.lower_const_operand(payload)),
            _ => None,
        }
    }

    fn lower_const_operand(&mut self, v: &Value) -> ValueId {
        if let Some((value, ty)) = self.const_value(v) {
            return self.emit_value(
                InstrKind::Const { value },
                ty.clone(),
                class_for_type(&ty),
                EffectSet::new(),
            );
        }
        // Constant kind without an IR representation: keep the type if we
        // can recover it (payload[1] is the constant's Ty).
        let ty = types::resolve_constexpr(self.cx.tables, v)
            .and_then(|p| p.as_array())
            .and_then(|a| a.get(1))
            .map_or(Type::Opaque("llbc: constant".to_owned()), |t| {
                self.ty_of_json(t)
            });
        self.emit_opaque_value("llbc.const".to_owned(), ty, None)
    }

    // ----- rvalues -----

    /// Lower an LLBC `Rvalue` JSON node; always yields a [`ValueId`],
    /// emitting `Opaque` for unrepresentable kinds.
    pub(super) fn lower_rvalue(&mut self, v: &Value) -> ValueId {
        let Value::Object(map) = v else {
            return self.opaque_rvalue(
                "llbc.rvalue::malformed",
                Type::Opaque("llbc: malformed rvalue".to_owned()),
            );
        };
        if map.len() != 1 {
            return self.opaque_rvalue(
                "llbc.rvalue::malformed",
                Type::Opaque("llbc: malformed rvalue".to_owned()),
            );
        }
        let (key, payload) = map.iter().next().expect("len checked");
        match key.as_str() {
            "Use" => {
                // Use(Operand, WithRetag) → [operand, _]
                let operand = payload.as_array().and_then(|a| a.first());
                match operand.and_then(|o| self.lower_operand(o)) {
                    Some(id) => id,
                    None => self.opaque_rvalue(
                        "llbc.rvalue::use",
                        Type::Opaque("llbc: unlowerable operand".to_owned()),
                    ),
                }
            }
            "Ref" => self.lower_ref_rvalue(payload),
            "RawPtr" => self.lower_raw_ptr_rvalue(payload),
            "BinaryOp" => self.lower_binary_op(payload),
            "UnaryOp" => self.lower_unary_op(payload),
            "NullaryOp" => self.lower_nullary_op(payload),
            "Discriminant" => self.lower_discriminant(payload),
            "Aggregate" => self.lower_aggregate(payload),
            "Repeat" => self.lower_repeat(payload),
            other => self.opaque_rvalue(
                &format!("llbc.rvalue::{other}"),
                Type::Opaque(format!("llbc: rvalue {other}")),
            ),
        }
    }

    fn opaque_rvalue(&mut self, op: &str, ty: Type) -> ValueId {
        self.emit_opaque_value(op.to_owned(), ty, None)
    }

    /// `Ref { place, kind, ptr_metadata }` — lowered as
    /// [`InstrKind::Ref`] producing a `Type::Ref` value. Places that
    /// cannot be represented (globals, unsupported projections) fall
    /// back to `Opaque`.
    fn lower_ref_rvalue(&mut self, payload: &Value) -> ValueId {
        let Some(place_json) = payload.get("place") else {
            return self.opaque_rvalue(
                "llbc.rvalue::ref",
                Type::Opaque("llbc: malformed ref".to_owned()),
            );
        };
        let pointee = self.place_ty(place_json);
        let mutable = matches!(
            payload.get("kind").and_then(Value::as_str),
            Some("Mut" | "TwoPhaseMut" | "UniqueImmutable")
        );
        // Lower the metadata operand for its effects, discard the value.
        if let Some(meta) = payload.get("ptr_metadata") {
            let _ = self.lower_operand(meta);
        }
        let ty = Type::Ref {
            mutable,
            pointee: Box::new(pointee),
        };
        match self.lower_place(place_json) {
            Some(place) => {
                let class = class_for_type(&ty);
                self.emit_value(InstrKind::Ref { place }, ty, class, EffectSet::new())
            }
            None => self.emit_opaque_value("llbc.rvalue::ref".to_owned(), ty, None),
        }
    }

    fn lower_raw_ptr_rvalue(&mut self, payload: &Value) -> ValueId {
        if let Some(meta) = payload.get("ptr_metadata") {
            let _ = self.lower_operand(meta);
        }
        self.opaque_rvalue(
            "llbc.rvalue::raw_ptr",
            Type::Opaque("llbc: raw pointer".to_owned()),
        )
    }

    /// `BinaryOp(op, lhs, rhs)`.
    fn lower_binary_op(&mut self, payload: &Value) -> ValueId {
        let Some(items) = payload.as_array() else {
            return self.opaque_rvalue(
                "llbc.binop::malformed",
                Type::Opaque("llbc: malformed binop".to_owned()),
            );
        };
        if items.len() != 3 {
            return self.opaque_rvalue(
                "llbc.binop::malformed",
                Type::Opaque("llbc: malformed binop".to_owned()),
            );
        }
        let op_json = &items[0];
        let Some(lhs) = self.lower_operand(&items[1]) else {
            return self.opaque_rvalue(
                "llbc.binop::operand",
                Type::Opaque("llbc: unlowerable operand".to_owned()),
            );
        };
        let Some(rhs) = self.lower_operand(&items[2]) else {
            return self.opaque_rvalue(
                "llbc.binop::operand",
                Type::Opaque("llbc: unlowerable operand".to_owned()),
            );
        };
        let lhs_ty = self.value_ty(lhs);
        // Comparison operators produce bool; arithmetic keeps lhs type.
        if let Some(cmp) = comparison_op(op_json) {
            return self.emit_value(
                InstrKind::Binary {
                    op: cmp,
                    lhs,
                    rhs,
                    semantics: OpSemantics::Compare,
                },
                Type::Bool,
                ValueClass::Scalar,
                EffectSet::new(),
            );
        }
        let Some((op, overflow)) = arith_op(op_json) else {
            return self.emit_opaque_value(
                "llbc.binop::cmp".to_owned(),
                Type::Opaque("llbc: Cmp result".to_owned()),
                None,
            );
        };
        let Some(semantics) = arith_semantics(&lhs_ty, overflow) else {
            return self.emit_opaque_value(
                format!("llbc.binop::{op:?}"),
                result_type(&lhs_ty),
                None,
            );
        };
        let ty = result_type(&lhs_ty);
        let class = class_for_type(&ty);
        let effects = if semantics.may_trap() {
            EffectSet::of([Effect::ExternalEffect])
        } else {
            EffectSet::new()
        };
        self.emit_value(
            InstrKind::Binary {
                op,
                lhs,
                rhs,
                semantics,
            },
            ty,
            class,
            effects,
        )
    }

    /// `UnaryOp(op, operand)`.
    fn lower_unary_op(&mut self, payload: &Value) -> ValueId {
        let Some(items) = payload.as_array() else {
            return self.opaque_rvalue(
                "llbc.unop::malformed",
                Type::Opaque("llbc: malformed unop".to_owned()),
            );
        };
        if items.len() != 2 {
            return self.opaque_rvalue(
                "llbc.unop::malformed",
                Type::Opaque("llbc: malformed unop".to_owned()),
            );
        }
        let Some(operand) = self.lower_operand(&items[1]) else {
            return self.opaque_rvalue(
                "llbc.unop::operand",
                Type::Opaque("llbc: unlowerable operand".to_owned()),
            );
        };
        let operand_ty = self.value_ty(operand);
        let op_json = &items[0];
        // Cast is the most common payload variant.
        if let Some(cast) = op_json.get("Cast") {
            return self.lower_cast(operand, &operand_ty, cast);
        }
        if let Some("Not") = op_json.as_str() {
            let semantics = match &operand_ty {
                Type::Bool => OpSemantics::Bool,
                Type::Int(it) => OpSemantics::Int(IntSemantics {
                    ty: *it,
                    overflow: OverflowPolicy::Wrapping,
                }),
                _ => {
                    return self.emit_opaque_value("llbc.unop::not".to_owned(), operand_ty, None);
                }
            };
            let class = class_for_type(&operand_ty);
            self.emit_value(
                InstrKind::Unary {
                    op: UnaryOp::Not,
                    operand,
                    semantics,
                },
                operand_ty,
                class,
                EffectSet::new(),
            )
        } else {
            if op_json.get("Neg").is_some() {
                let semantics = match &operand_ty {
                    Type::Int(it) => Some(OpSemantics::Int(IntSemantics {
                        ty: *it,
                        overflow: OverflowPolicy::Wrapping,
                    })),
                    Type::Float(ft) => Some(OpSemantics::Float { ty: *ft }),
                    _ => None,
                };
                let Some(semantics) = semantics else {
                    return self.emit_opaque_value("llbc.unop::neg".to_owned(), operand_ty, None);
                };
                let class = class_for_type(&operand_ty);
                return self.emit_value(
                    InstrKind::Unary {
                        op: UnaryOp::Neg,
                        operand,
                        semantics,
                    },
                    operand_ty,
                    class,
                    EffectSet::new(),
                );
            }
            self.emit_opaque_value(
                "llbc.unop::vtable_lookup".to_owned(),
                Type::Opaque("llbc: vtable lookup".to_owned()),
                None,
            )
        }
    }

    /// `CastKind` payload → [`InstrKind::Cast`].
    fn lower_cast(&mut self, operand: ValueId, from: &Type, cast: &Value) -> ValueId {
        let to = cast_target_type(self, cast);
        let semantics = cast_semantics(from, &to);
        let class = class_for_type(&to);
        self.emit_value(
            InstrKind::Cast {
                operand,
                to: to.clone(),
                semantics,
            },
            to,
            class,
            EffectSet::new(),
        )
    }

    /// `NullaryOp` → runtime-check flags as bool constants.
    fn lower_nullary_op(&mut self, payload: &Value) -> ValueId {
        let checks = &self.cx.llbc.translated.runtime_checks;
        let value = match payload.as_str() {
            Some("UbChecks") => Some(checks.ub_checks),
            Some("OverflowChecks") => Some(checks.overflow_checks),
            Some("ContractChecks") => Some(checks.contract_checks),
            _ => None,
        };
        match value {
            Some(b) => self.emit_value(
                InstrKind::Const {
                    value: ConstValue::Bool(b),
                },
                Type::Bool,
                ValueClass::Scalar,
                EffectSet::new(),
            ),
            None => self.emit_opaque_value("llbc.nullary".to_owned(), Type::Bool, None),
        }
    }

    /// `Discriminant(place)` → `Read` producing an `isize` value.
    fn lower_discriminant(&mut self, payload: &Value) -> ValueId {
        match self.lower_place(payload) {
            Some(place) => self.emit_value(
                InstrKind::Read { place },
                Type::Int(IntTy::Isize),
                ValueClass::Scalar,
                EffectSet::new(),
            ),
            None => self.emit_opaque_value(
                "llbc.discriminant".to_owned(),
                Type::Int(IntTy::Isize),
                None,
            ),
        }
    }

    /// `Aggregate(kind, operands)`.
    fn lower_aggregate(&mut self, payload: &Value) -> ValueId {
        let Some(items) = payload.as_array() else {
            return self.opaque_rvalue(
                "llbc.aggregate::malformed",
                Type::Opaque("llbc: malformed aggregate".to_owned()),
            );
        };
        if items.len() != 2 {
            return self.opaque_rvalue(
                "llbc.aggregate::malformed",
                Type::Opaque("llbc: malformed aggregate".to_owned()),
            );
        }
        let kind_json = &items[0];
        let operands_json = items[1].as_array().cloned().unwrap_or_default();
        let mut fields = Vec::with_capacity(operands_json.len());
        for operand in &operands_json {
            match self.lower_operand(operand) {
                Some(id) => fields.push(id),
                None => {
                    return self.opaque_rvalue(
                        "llbc.aggregate::operand",
                        Type::Opaque("llbc: unlowerable operand".to_owned()),
                    );
                }
            }
        }
        let field_tys: Vec<Type> = fields.iter().map(|&f| self.value_ty(f)).collect();
        let Some((kind, ty)) = aggregate_kind(self, kind_json, &field_tys) else {
            return self.emit_opaque_value(
                "llbc.aggregate".to_owned(),
                Type::Opaque("llbc: aggregate".to_owned()),
                None,
            );
        };
        let class = class_for_type(&ty);
        self.emit_value(
            InstrKind::Aggregate { kind, fields },
            ty,
            class,
            EffectSet::new(),
        )
    }

    /// `Repeat { operand, count, .. }` — `[x; N]`; lowered as `Opaque`
    /// producing an array-typed value (the IR has no repeat instruction).
    fn lower_repeat(&mut self, payload: &Value) -> ValueId {
        let operand = payload.get("operand").and_then(|o| self.lower_operand(o));
        let elem_ty = operand.map_or(Type::Opaque("llbc: repeat element".to_owned()), |id| {
            self.value_ty(id)
        });
        let len = payload
            .get("count")
            .and_then(|c| types::const_usize(self.cx.tables, &self.cx.llbc.translated, c));
        let ty = Type::Array {
            element: Box::new(elem_ty),
            len,
        };
        self.emit_opaque_value("llbc.rvalue::repeat".to_owned(), ty, None)
    }

    // ----- calls -----

    /// Lower a `Call { func, args, safety }` JSON node into
    /// `(InstrKind, return_ty, effects)` without emitting the instruction —
    /// the caller decides `produces`/destination.
    pub(super) fn lower_call_impl(&mut self, call: &Value) -> (InstrKind, Type, EffectSet) {
        let func = call.get("func");
        let args_json = call.get("args").and_then(Value::as_array);
        let mut args = Vec::new();
        if let Some(args_json) = args_json {
            for arg in args_json {
                match self.lower_operand(arg) {
                    Some(id) => args.push(id),
                    None => {
                        // Keep arity: placeholder opaque value.
                        args.push(self.emit_opaque_value(
                            "llbc.call::arg".to_owned(),
                            Type::Opaque("llbc: unlowerable argument".to_owned()),
                            None,
                        ));
                    }
                }
            }
        }
        let (target, ret_ty) = self.call_target(func);
        match target {
            CallTarget::Direct { .. } => {
                (InstrKind::Call { target, args }, ret_ty, EffectSet::new())
            }
            other => (
                InstrKind::Opaque {
                    op: OpaqueOp {
                        operation: opaque_call_op(&other),
                        call: Some(OpaqueCall {
                            target: other,
                            args,
                        }),
                        cost: OpaqueCost::Unknown,
                        termination: OpaqueTermination::Unknown,
                    },
                },
                ret_ty,
                opaque_effects(),
            ),
        }
    }

    /// Resolve a `FnOperand` JSON node to a [`CallTarget`] and the callee's
    /// return type.
    fn call_target(&mut self, func: Option<&Value>) -> (CallTarget, Type) {
        let Some(func) = func else {
            return (CallTarget::Dynamic, Type::Opaque("llbc: call".to_owned()));
        };
        let Value::Object(map) = func else {
            return (CallTarget::Dynamic, Type::Opaque("llbc: call".to_owned()));
        };
        if map.len() != 1 {
            return (CallTarget::Dynamic, Type::Opaque("llbc: call".to_owned()));
        }
        let (key, payload) = map.iter().next().expect("len checked");
        match key.as_str() {
            "Regular" => self.regular_call_target(payload),
            // Dynamic(Box<Operand>, RegionArgs): indirect call.
            _ => (
                CallTarget::Dynamic,
                Type::Opaque("llbc: dynamic call".to_owned()),
            ),
        }
    }

    /// `FnPtr { kind: {Fun(id) | Trait(..)}, generics }`.
    fn regular_call_target(&mut self, fn_ptr: &Value) -> (CallTarget, Type) {
        let kind = fn_ptr.get("kind");
        let fun_id = kind.and_then(|k| k.get("Fun")).and_then(Value::as_u64);
        let Some(id) = fun_id else {
            // `FnPtrKind::Trait(TraitRef, TraitMethodId)`: a trait-method
            // call. The impl is chosen by monomorphization, which this
            // lowering does not perform — resolve what is provable and
            // otherwise keep the trait-method identity as the target.
            if let Some(trait_payload) = kind.and_then(|k| k.get("Trait")) {
                return self.trait_call_target(trait_payload);
            }
            return (
                CallTarget::Dynamic,
                Type::Opaque("llbc: trait call".to_owned()),
            );
        };
        let ret_ty = self
            .cx
            .sig_tys
            .get(&id)
            .cloned()
            .unwrap_or(Type::Opaque("llbc: call".to_owned()));
        if let Some(&index) = self.cx.fun_ids.get(&id) {
            (
                CallTarget::Direct {
                    function: ac_frontend::FunctionId(index),
                },
                ret_ty,
            )
        } else {
            (
                CallTarget::External {
                    path: self.external_path(id),
                    library: self.external_library(id),
                },
                ret_ty,
            )
        }
    }

    /// `FnPtrKind::Trait` payload `[Dedup<TraitRef>, TraitMethodId]`.
    ///
    /// Resolution policy (pre-monomorphization, so impl selection is only
    /// provable for concrete self types):
    ///
    /// - A *local* impl/default method whose `trait_ref` generic arguments
    ///   (`[Self, trait args…]`) lower to exactly the call site's arguments
    ///   with no [`Type::Opaque`] on either side resolves to
    ///   [`CallTarget::Direct`] — the callee body is analyzed.
    /// - Everything else keeps the trait-method identity as an
    ///   [`CallTarget::External`] path of the form
    ///   `<trait def path>::<method>` (e.g.
    ///   `core::convert::AsRef::as_ref`). Downstream classifiers match on
    ///   this canonical trait-method label; the impl is monomorphization
    ///   dependent and its rendered def path would lose the trait segment
    ///   anyway (`{Impl}` path elements are skipped by [`types::render_name`]).
    /// - When the trait declaration or method cannot be identified at all,
    ///   the call degrades to [`CallTarget::Dynamic`] as before.
    fn trait_call_target(&mut self, payload: &Value) -> (CallTarget, Type) {
        let dynamic = || {
            (
                CallTarget::Dynamic,
                Type::Opaque("llbc: trait call".to_owned()),
            )
        };
        let Some(items) = payload.as_array() else {
            return dynamic();
        };
        if items.len() != 2 {
            return dynamic();
        }
        // `Dedup<TraitRef>` → `{kind, trait_decl_ref}`.
        let Some(trait_ref) = dedup::resolve_dedup(&self.cx.tables.trait_ref, &items[0]) else {
            return dynamic();
        };
        let Some(trait_decl_ref) = trait_ref.get("trait_decl_ref") else {
            return dynamic();
        };
        let Some(trait_id) = trait_decl_ref.get("id").and_then(Value::as_u64) else {
            return dynamic();
        };
        let Some(method_id) = items[1].as_u64() else {
            return dynamic();
        };
        let Some(tdecl) = self
            .cx
            .llbc
            .translated
            .trait_decls
            .get(usize::try_from(trait_id).unwrap_or(usize::MAX))
            .and_then(|d| d.as_ref())
        else {
            return dynamic();
        };
        let trait_path = tdecl
            .get("item_meta")
            .and_then(|m| m.get("name"))
            .and_then(Value::as_array)
            .map_or_else(
                || format!("<llbc trait {trait_id}>"),
                |n| types::render_name_elems(n),
            );
        let method = Self::trait_method_entry(tdecl, trait_id, method_id);
        let (method_name, ret_ty) = method.map_or_else(
            || {
                (
                    format!("<method {method_id}>"),
                    Type::Opaque("llbc: trait call".to_owned()),
                )
            },
            |m| {
                let name = m
                    .get("skip_binder")
                    .and_then(|s| s.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("<unnamed>")
                    .to_owned();
                let ret = m
                    .get("skip_binder")
                    .and_then(|s| s.get("signature"))
                    .and_then(|s| s.get("output"))
                    .map_or(Type::Opaque("llbc: trait call".to_owned()), |t| {
                        self.ty_of_json(t)
                    });
                (name, ret)
            },
        );
        let label = format!("{trait_path}::{method_name}");

        // Call-site trait arguments: `[Self, trait args…]`, dedup-shaped.
        let call_types: Vec<Type> = trait_decl_ref
            .get("generics")
            .and_then(|g| g.get("types"))
            .and_then(Value::as_array)
            .map(|types| types.iter().map(|t| self.ty_of_json(t)).collect())
            .unwrap_or_default();
        // Concrete impl match → local callees become `Direct`.
        if !call_types.is_empty()
            && !call_types.iter().any(types::type_has_opaque)
            && let Some(fun_id) = self.resolve_trait_method(trait_id, method_id, &call_types)
        {
            return self.fun_call_target(fun_id, ret_ty, Some(label));
        }
        // No impl candidates at all → the trait default (if any) is the
        // only possible callee.
        if let Some(fun_id) = self.default_trait_method(trait_id, method_id) {
            return self.fun_call_target(fun_id, ret_ty, Some(label));
        }
        (
            CallTarget::External {
                path: label,
                library: self.trait_library(trait_id),
            },
            ret_ty,
        )
    }

    /// The `methods[method_id]` entry of a trait decl, verified against
    /// the entry's `kind.TraitMethod` tag when present (the `methods`
    /// array is an `IndexMap`; position alone is not a guaranteed id).
    fn trait_method_entry(tdecl: &Value, trait_id: u64, method_id: u64) -> Option<&Value> {
        let methods = tdecl.get("methods")?.as_array()?;
        let matches = |m: &Value| {
            m.get("kind")
                .and_then(|k| k.get("TraitMethod"))
                .and_then(Value::as_array)
                .is_some_and(|pair| {
                    pair.first().and_then(Value::as_u64) == Some(trait_id)
                        && pair.get(1).and_then(Value::as_u64) == Some(method_id)
                })
        };
        if let Some(m) = methods.iter().find(|m| matches(m)) {
            return Some(m);
        }
        methods.get(usize::try_from(method_id).unwrap_or(usize::MAX))
    }

    /// Find the `FunDeclId` of a *concrete* impl of `(trait_id,
    /// method_id)` whose `trait_ref` generic arguments equal
    /// `call_types` exactly. Generic impls (any [`Type::Opaque`] on
    /// either side) never match — unification is out of scope.
    fn resolve_trait_method(
        &mut self,
        trait_id: u64,
        method_id: u64,
        call_types: &[Type],
    ) -> Option<u64> {
        let candidates = self
            .cx
            .trait_method_impls
            .get(&(trait_id, method_id))
            .cloned()
            .unwrap_or_default();
        for cand in candidates.iter().filter(|c| !c.is_default) {
            let impl_types: Vec<Type> = cand.types.iter().map(|t| self.ty_of_json(t)).collect();
            if impl_types.len() != call_types.len() || impl_types.iter().any(types::type_has_opaque)
            {
                continue;
            }
            if impl_types.iter().zip(call_types).all(|(a, b)| a == b) {
                return Some(cand.fun_id);
            }
        }
        None
    }

    /// The `FunDeclId` of the trait's default method, usable only when
    /// the trait has *no* impl candidates at all — otherwise an
    /// unmatched generic impl could still apply.
    fn default_trait_method(&self, trait_id: u64, method_id: u64) -> Option<u64> {
        let candidates = self.cx.trait_method_impls.get(&(trait_id, method_id))?;
        if candidates.iter().any(|c| !c.is_default) {
            return None;
        }
        candidates.iter().find(|c| c.is_default).map(|c| c.fun_id)
    }

    /// Shared `FunDeclId` → [`CallTarget`] mapping for `Fun` and
    /// resolved trait calls. `external_path` overrides the rendered def
    /// path for trait resolutions (the trait-method label).
    fn fun_call_target(
        &self,
        id: u64,
        ret_ty: Type,
        external_path: Option<String>,
    ) -> (CallTarget, Type) {
        if let Some(&index) = self.cx.fun_ids.get(&id) {
            (
                CallTarget::Direct {
                    function: ac_frontend::FunctionId(index),
                },
                ret_ty,
            )
        } else {
            (
                CallTarget::External {
                    path: external_path.unwrap_or_else(|| self.external_path(id)),
                    library: self.external_library(id),
                },
                ret_ty,
            )
        }
    }

    /// Library identity for a trait declaration (crate name from the
    /// first path element of its name).
    fn trait_library(&self, trait_id: u64) -> Option<LibraryRef> {
        let decl = self
            .cx
            .llbc
            .translated
            .trait_decls
            .get(usize::try_from(trait_id).unwrap_or(usize::MAX))?
            .as_ref()?;
        let crate_name = decl
            .get("item_meta")?
            .get("name")?
            .as_array()?
            .first()?
            .get("Ident")?
            .as_array()?
            .first()?
            .as_str()?
            .to_owned();
        Some(LibraryRef {
            name: crate_name,
            version: "unknown".to_owned(),
        })
    }

    /// Display path for a non-lowered `FunDeclId`.
    fn external_path(&self, id: u64) -> String {
        self.cx.llbc.translated.fun_decl(id).map_or_else(
            || format!("<llbc fun {id}>"),
            |d| types::render_name(&d.item_meta.name),
        )
    }

    /// Library identity for a non-local `FunDeclId` (crate name from the
    /// item path's first segment, version unknown).
    fn external_library(&self, id: u64) -> Option<LibraryRef> {
        let decl = self.cx.llbc.translated.fun_decl(id)?;
        if decl.item_meta.is_local {
            return None;
        }
        let crate_name = decl
            .item_meta
            .name
            .0
            .first()
            .and_then(|e| e.get("Ident"))
            .and_then(|i| i.as_array())
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .unwrap_or("<unknown>")
            .to_owned();
        Some(LibraryRef {
            name: crate_name,
            version: "unknown".to_owned(),
        })
    }
}

// ----- free helpers -----

pub(super) fn opaque_effects() -> EffectSet {
    EffectSet::of([Effect::Unknown, Effect::ExternalEffect])
}

pub(super) fn class_for_type(ty: &Type) -> ValueClass {
    match ty {
        Type::Int(_) | Type::Float(_) | Type::Bool | Type::Char => ValueClass::Scalar,
        Type::Ref { .. } => ValueClass::Reference,
        Type::Str | Type::Slice { .. } | Type::Array { .. } | Type::Tuple(_) | Type::Adt { .. } => {
            ValueClass::Aggregate
        }
        Type::Unit => ValueClass::Aggregate,
        Type::Never | Type::Function { .. } | Type::Opaque(_) => ValueClass::Unclassified,
    }
}

/// Result type of an arithmetic/bitwise op: the operand type.
fn result_type(ty: &Type) -> Type {
    ty.clone()
}

/// Comparison `BinOp` JSON node → `BinaryOp`, or `None`.
fn comparison_op(v: &Value) -> Option<BinaryOp> {
    match v.as_str() {
        Some("Eq") => Some(BinaryOp::Eq),
        Some("Ne") => Some(BinaryOp::Ne),
        Some("Lt") => Some(BinaryOp::Lt),
        Some("Le") => Some(BinaryOp::Le),
        Some("Gt") => Some(BinaryOp::Gt),
        Some("Ge") => Some(BinaryOp::Ge),
        _ => None,
    }
}

/// Arithmetic `BinOp` JSON node → `(BinaryOp, OverflowPolicy)`.
fn arith_op(v: &Value) -> Option<(BinaryOp, OverflowPolicy)> {
    // "Panic" maps to the only non-wrapping IR policy; "Wrap" and
    // UB-mode overflow (no IR policy — the operation is UB on overflow
    // anyway) all map to wrapping.
    let overflow = |s: &str| match s {
        "Panic" => OverflowPolicy::Panicking,
        _ => OverflowPolicy::Wrapping,
    };
    if let Some(name) = v.as_str() {
        return match name {
            "BitXor" => Some((BinaryOp::BitXor, OverflowPolicy::Wrapping)),
            "BitAnd" => Some((BinaryOp::BitAnd, OverflowPolicy::Wrapping)),
            "BitOr" => Some((BinaryOp::BitOr, OverflowPolicy::Wrapping)),
            _ => None,
        };
    }
    let Value::Object(map) = v else { return None };
    if map.len() != 1 {
        return None;
    }
    let (key, mode) = map.iter().next()?;
    let mode = mode.as_str().unwrap_or("Wrap");
    let op = match key.as_str() {
        "Add" => BinaryOp::Add,
        "Sub" => BinaryOp::Sub,
        "Mul" => BinaryOp::Mul,
        "Div" => BinaryOp::Div,
        "Rem" => BinaryOp::Rem,
        "Shl" => BinaryOp::Shl,
        "Shr" => BinaryOp::Shr,
        _ => return None,
    };
    Some((op, overflow(mode)))
}

/// Integer/float semantics for an arithmetic `BinaryOp` given the operand type.
fn arith_semantics(ty: &Type, overflow: OverflowPolicy) -> Option<OpSemantics> {
    match ty {
        Type::Int(it) => Some(OpSemantics::Int(IntSemantics { ty: *it, overflow })),
        Type::Float(ft) => Some(OpSemantics::Float { ty: *ft }),
        _ => None,
    }
}

/// Cast target type from a `CastKind` JSON payload.
fn cast_target_type(fx: &mut FunctionLowerer<'_, '_>, cast: &Value) -> Type {
    let Value::Object(map) = cast else {
        return Type::Opaque("llbc: cast".to_owned());
    };
    if map.len() != 1 {
        return Type::Opaque("llbc: cast".to_owned());
    }
    let (key, payload) = map.iter().next().expect("len checked");
    match key.as_str() {
        "Scalar" => scalar_cast_ty(payload),
        "RawPtr" => Type::Opaque("llbc: raw pointer".to_owned()),
        "PtrExposeProvenance" => int_ty_by_name(payload.as_str()),
        "PtrWithExposedProvenance" | "Subtype" | "Transmute" | "BoxDerefTransmute" => {
            fx.ty_of_json(payload)
        }
        "Unsize" | "Concretize" => payload
            .as_array()
            .and_then(|a| a.first())
            .map_or(Type::Opaque("llbc: unsize".to_owned()), |ty| {
                fx.ty_of_json(ty)
            }),
        // FnDefToFnPtr / FnPtrToUnsafe carry no payload.
        _ => Type::Opaque(format!("llbc: cast {key}")),
    }
}

fn int_ty_by_name(name: Option<&str>) -> Type {
    let ty = match name {
        Some("Isize") => IntTy::Isize,
        Some("I8") => IntTy::I8,
        Some("I16") => IntTy::I16,
        Some("I32") => IntTy::I32,
        Some("I64") => IntTy::I64,
        Some("I128") => IntTy::I128,
        Some("Usize") => IntTy::Usize,
        Some("U8") => IntTy::U8,
        Some("U16") => IntTy::U16,
        Some("U32") => IntTy::U32,
        Some("U64") => IntTy::U64,
        Some("U128") => IntTy::U128,
        _ => return Type::Opaque("llbc: provenance int".to_owned()),
    };
    Type::Int(ty)
}

fn scalar_cast_ty(payload: &Value) -> Type {
    // ScalarTy JSON: {"Integer":{"Signed":"I32"}} etc.
    let Value::Object(map) = payload else {
        return Type::Opaque("llbc: scalar cast".to_owned());
    };
    if map.len() != 1 {
        return Type::Opaque("llbc: scalar cast".to_owned());
    }
    let (key, inner) = map.iter().next().expect("len checked");
    match key.as_str() {
        "Integer" => {
            let Value::Object(im) = inner else {
                return Type::Opaque("llbc: scalar cast".to_owned());
            };
            if im.len() != 1 {
                return Type::Opaque("llbc: scalar cast".to_owned());
            }
            let (sign, name) = im.iter().next().expect("len checked");
            let Some(name_str) = name.as_str() else {
                return Type::Opaque("llbc: scalar cast".to_owned());
            };
            let signed = sign == "Signed";
            let ty = match (signed, name_str) {
                (true, "Isize") => IntTy::Isize,
                (true, "I8") => IntTy::I8,
                (true, "I16") => IntTy::I16,
                (true, "I32") => IntTy::I32,
                (true, "I64") => IntTy::I64,
                (true, "I128") => IntTy::I128,
                (false, "Usize") => IntTy::Usize,
                (false, "U8") => IntTy::U8,
                (false, "U16") => IntTy::U16,
                (false, "U32") => IntTy::U32,
                (false, "U64") => IntTy::U64,
                (false, "U128") => IntTy::U128,
                _ => return Type::Opaque("llbc: scalar cast".to_owned()),
            };
            Type::Int(ty)
        }
        "Float" => match inner.as_str() {
            Some("F32") => Type::Float(FloatTy::F32),
            Some("F64") => Type::Float(FloatTy::F64),
            _ => Type::Opaque("llbc: scalar cast".to_owned()),
        },
        "Bool" => Type::Bool,
        "Char" => Type::Char,
        _ => Type::Opaque("llbc: scalar cast".to_owned()),
    }
}

/// Choose [`CastSemantics`] from operand/target types.
fn cast_semantics(from: &Type, to: &Type) -> CastSemantics {
    match (from, to) {
        (Type::Int(_), Type::Int(_)) => CastSemantics::IntToInt {
            overflow: OverflowPolicy::Wrapping,
        },
        (Type::Int(_), Type::Float(_)) => CastSemantics::IntToFloat,
        (Type::Float(_), Type::Int(_)) => CastSemantics::FloatToInt,
        (Type::Float(_), Type::Float(_)) => CastSemantics::FloatToFloat,
        (Type::Ref { .. }, Type::Int(_)) => CastSemantics::PtrToInt,
        (Type::Int(_), Type::Ref { .. }) => CastSemantics::IntToPtr,
        _ => CastSemantics::PtrToPtr,
    }
}

/// `AggregateKind` JSON → `(AggregateKind, Type)`.
fn aggregate_kind(
    fx: &mut FunctionLowerer<'_, '_>,
    kind_json: &Value,
    field_tys: &[Type],
) -> Option<(AggregateKind, Type)> {
    let Value::Object(map) = kind_json else {
        return None;
    };
    if map.len() != 1 {
        return None;
    }
    let (key, payload) = map.iter().next()?;
    match key.as_str() {
        "Adt" => {
            // Adt(TypeDeclRef, Option<VariantId>, Option<FieldId>) →
            // [{"id","generics","builtin"}, variant, field]
            let items = payload.as_array()?;
            let tref = items.first()?;
            let variant = items.get(1).and_then(|v| {
                if v.is_null() {
                    None
                } else {
                    v.as_u64().map(|n| u32::try_from(n).unwrap_or(u32::MAX))
                }
            });
            let union_field = items.get(2).is_some_and(|f| !f.is_null());
            if union_field {
                return None; // union writes unsupported
            }
            let builtin = tref.get("builtin").and_then(Value::as_str);
            let id = tref.get("id").and_then(Value::as_u64);
            let args: Vec<Type> = tref
                .get("generics")
                .and_then(|g| g.get("types"))
                .and_then(Value::as_array)
                .map(|types| types.iter().map(|t| fx.ty_of_json(t)).collect())
                .unwrap_or_default();
            match builtin {
                Some("Tuple") => {
                    let ty = if field_tys.is_empty() {
                        Type::Unit
                    } else {
                        Type::Tuple(field_tys.to_vec())
                    };
                    Some((AggregateKind::Tuple, ty))
                }
                Some("Str") => None,
                _ => {
                    let path = id
                        .and_then(|i| fx.cx.llbc.translated.type_decl(i))
                        .map(|d| types::render_name(&d.item_meta.name))
                        .or_else(|| builtin.map(|b| format!("builtin::{b}")))
                        .unwrap_or_else(|| "<llbc adt>".to_owned());
                    let ty = Type::Adt {
                        path: path.clone(),
                        args: args.clone(),
                    };
                    Some((AggregateKind::Adt { path, variant }, ty))
                }
            }
        }
        "Array" => {
            // Array(Ty, ConstantExpr, Option<TraitRef>) → [ty, count, _]
            let items = payload.as_array()?;
            let elem_ty = items
                .first()
                .map_or(Type::Opaque("llbc: array element".to_owned()), |t| {
                    fx.ty_of_json(t)
                });
            let len = items
                .get(1)
                .and_then(|c| types::const_usize(fx.cx.tables, &fx.cx.llbc.translated, c));
            Some((
                AggregateKind::Array,
                Type::Array {
                    element: Box::new(elem_ty),
                    len,
                },
            ))
        }
        _ => None,
    }
}

/// Operation tag for opaque-wrapped calls.
fn opaque_call_op(target: &CallTarget) -> String {
    match target {
        CallTarget::External { path, .. } => format!("llbc.call::external::{path}"),
        CallTarget::Dynamic => "llbc.call::dynamic".to_owned(),
        CallTarget::Direct { .. } => "llbc.call::direct".to_owned(),
    }
}
