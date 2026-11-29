//! Statement- and function-level lowering.
//!
//! [`FunctionLowerer`] walks one LLBC [`FunDecl`] and emits an
//! [`ac_frontend::Function`]. The memory model is deliberately simple:
//! MIR locals have no SSA counterpart, so each function gets a synthetic
//! "local frame" aggregate value and local `i` is modeled as
//! `frame.field(i)` projections — places (including nested projections)
//! stay structured, and stores/reads through them preserve MIR's memory
//! semantics without inventing phi nodes.
//!
//! Control flow maps directly: `Loop` → `InstrKind::Loop`,
//! `Switch` → `InstrKind::Match`, `Break`/`Continue` → labeled
//! `InstrKind::Break`/`Continue`, `Return` → `InstrKind::Return`. LLBC
//! `while` loops arrive already desugared as `Loop` + `Switch` +
//! `Break`/`Continue`, so no special-casing is needed.
//!
//! Anything without an IR equivalent becomes [`InstrKind::Opaque`] with an
//! `llbc.*` operation tag and `{Unknown, ExternalEffect}` effects.

use ac_frontend::{
    AbortKind, AggregateKind, BinaryOp, Block, ConstValue, Effect, EffectSet, Instr, InstrKind,
    IntTy, Label, LoopKind, MatchArm, OpSemantics, OpaqueCall, OpaqueCost, OpaqueOp,
    OpaqueTermination, Param, Pattern, Place, Position, Projection, Signature, SourceSpan, Type,
    ValueClass, ValueId, ValueInfo, ValueOrigin,
};
use ac_llbc::{Body, ExprBody, FunDecl, ItemOpacity, KnownStatementKind, Statement, StatementKind};
use serde_json::Value;

use crate::expr;
use crate::types;
use crate::{Lowering, SpanInfo};

/// Per-function lowering state.
pub(crate) struct FunctionLowerer<'a, 'b> {
    /// Shared lowering context (tables, file map, stats, diagnostics).
    pub(super) cx: &'b mut Lowering<'a>,
    /// The function declaration being lowered.
    decl: &'a FunDecl,
    /// The `FunDeclId`.
    def_id: u64,
    /// Value table under construction.
    pub(super) values: Vec<ValueInfo>,
    /// Instructions of the block currently under construction.
    pub(super) instrs: Vec<Instr>,
    /// Parameters (bound before the body).
    params: Vec<Param>,
    /// The synthetic local-frame aggregate value.
    pub(super) frame: ValueId,
    /// Span/macro flag applied to subsequently emitted instructions.
    cur: SpanInfo,
    /// Enclosing loop labels, innermost last.
    labels: Vec<Label>,
    /// Fresh label counter.
    label_counter: u32,
}

impl<'a, 'b> FunctionLowerer<'a, 'b> {
    pub(crate) fn new(cx: &'b mut Lowering<'a>, decl: &'a FunDecl, def_id: u64) -> Self {
        Self {
            cx,
            decl,
            def_id,
            values: Vec::new(),
            instrs: Vec::new(),
            params: Vec::new(),
            frame: ValueId(0),
            cur: SpanInfo {
                span: SourceSpan {
                    file: ac_frontend::FileId(0),
                    start: Position { line: 0, column: 0 },
                    end: Position { line: 0, column: 0 },
                },
                macro_origin: false,
            },
            labels: Vec::new(),
            label_counter: 0,
        }
    }

    /// Lower the whole declaration into an [`ac_frontend::Function`].
    pub(crate) fn lower(mut self) -> ac_frontend::Function {
        self.setup_signature_and_frame();
        match &self.decl.body {
            // Only fully-transparent items get their bodies lowered; opaque
            // or foreign local items keep an opaque body so direct calls
            // still resolve to a known signature.
            Body::Structured(expr_body)
                if self.decl.item_meta.opacity == ItemOpacity::Transparent =>
            {
                self.lower_structured(expr_body);
            }
            other => {
                self.cx.stats.functions_opaque_body += 1;
                self.cx.diagnostics.push(crate::Diagnostic {
                    function: Some(self.def_id),
                    function_name: Some(types::render_name(&self.decl.item_meta.name)),
                    kind: crate::DiagnosticKind::UnsupportedBody,
                    message: format!("body kind {} cannot be lowered", body_kind_name(other)),
                });
                self.emit_opaque_stmt(format!("llbc.body::{}", body_kind_name(other)));
                self.emit(InstrKind::Return { value: None }, None, EffectSet::new());
            }
        }
        self.finish()
    }

    fn setup_signature_and_frame(&mut self) {
        let decl = self.decl;
        // Parameters: MIR args are locals 1..=arg_count; types come from
        // the signature (locals carry the same types, signature is
        // authoritative for the IR contract).
        let (arg_count, local_names) = match &decl.body {
            Body::Structured(body) => (
                usize::try_from(body.locals.arg_count).unwrap_or(usize::MAX),
                body.locals
                    .locals
                    .iter()
                    .map(|l| l.name.clone())
                    .collect::<Vec<_>>(),
            ),
            _ => (
                decl.signature.inputs.len(),
                vec![None; decl.signature.inputs.len() + 1],
            ),
        };
        let mut param_tys = Vec::with_capacity(arg_count);
        for input in decl.signature.inputs.iter().take(arg_count) {
            param_tys.push(self.ty_of_dedup(input));
        }
        while param_tys.len() < arg_count {
            param_tys.push(Type::Opaque("llbc: missing param ty".to_owned()));
        }
        for (i, ty) in param_tys.iter().enumerate() {
            let class = expr::class_for_type(ty);
            // Param values carry `ValueOrigin::Param` — the IR validator
            // requires every param to bind such an entry exactly once.
            let id = ValueId(u32::try_from(self.values.len()).unwrap_or(u32::MAX));
            self.values.push(ValueInfo {
                ty: ty.clone(),
                class,
                origin: ValueOrigin::Param { index: i },
            });
            // Local index i+1 holds argument i (local 0 is the return place).
            let pname = local_names.get(i + 1).cloned().flatten();
            self.params.push(Param {
                name: pname,
                value: id,
            });
        }
        // Local-frame aggregate: opaque-typed storage root.
        let frame_ty = Type::Opaque("llbc local frame".to_owned());
        self.frame = self.alloc_value(frame_ty, ValueClass::Allocation);
        self.emit(
            InstrKind::Aggregate {
                kind: AggregateKind::Adt {
                    path: "<llbc locals>".to_owned(),
                    variant: None,
                },
                fields: Vec::new(),
            },
            Some(self.frame),
            EffectSet::new(),
        );
        // Move arguments from params into their locals (local i+1).
        let param_values: Vec<ValueId> = self.params.iter().map(|p| p.value).collect();
        for (i, value) in param_values.iter().enumerate() {
            let place = Place {
                root: self.frame,
                projections: vec![Projection::Field(u32::try_from(i + 1).unwrap_or(u32::MAX))],
            };
            self.emit(
                InstrKind::Store {
                    place,
                    value: *value,
                },
                None,
                EffectSet::new(),
            );
        }
    }

    fn lower_structured(&mut self, body: &ExprBody) {
        if let Some(info) = self.cx.span_of(&body.span) {
            self.cur = info;
        }
        self.lower_block(&body.body);
    }

    fn finish(mut self) -> ac_frontend::Function {
        let decl = self.decl;
        let return_ty = self
            .cx
            .sig_tys
            .get(&self.def_id)
            .cloned()
            .unwrap_or(Type::Unit);
        let span = self
            .cx
            .span_of(&decl.item_meta.span)
            .unwrap_or_else(|| self.fallback_span())
            .span;
        ac_frontend::Function {
            name: types::render_name(&decl.item_meta.name),
            library: None,
            signature: Signature {
                params: self.params,
                return_ty,
            },
            values: self.values,
            body: Block::of(self.instrs),
            span,
        }
    }

    // ----- instruction plumbing -----

    pub(super) fn alloc_value(&mut self, ty: Type, class: ValueClass) -> ValueId {
        let id = ValueId(u32::try_from(self.values.len()).unwrap_or(u32::MAX));
        self.values.push(ValueInfo {
            ty,
            class,
            origin: ValueOrigin::Instruction,
        });
        id
    }

    /// Emit an instruction under the current span/macro context.
    pub(super) fn emit(&mut self, kind: InstrKind, produces: Option<ValueId>, effects: EffectSet) {
        self.cx.stats.instructions += 1;
        if let InstrKind::Opaque { op } = &kind {
            self.cx.stats.opaque_instructions += 1;
            *self
                .cx
                .stats
                .opaque_operations
                .entry(op.operation.clone())
                .or_insert(0) += 1;
        }
        self.instrs.push(Instr {
            span: self.cur.span,
            macro_origin: self.cur.macro_origin,
            produces,
            effects,
            kind,
        });
    }

    pub(super) fn emit_value(
        &mut self,
        kind: InstrKind,
        ty: Type,
        class: ValueClass,
        effects: EffectSet,
    ) -> ValueId {
        let id = self.alloc_value(ty, class);
        self.emit(kind, Some(id), effects);
        id
    }

    pub(super) fn emit_opaque_value(
        &mut self,
        operation: String,
        ty: Type,
        call: Option<OpaqueCall>,
    ) -> ValueId {
        let class = expr::class_for_type(&ty);
        self.emit_value(
            InstrKind::Opaque {
                op: OpaqueOp {
                    operation,
                    call,
                    cost: OpaqueCost::Unknown,
                    termination: OpaqueTermination::Unknown,
                },
            },
            ty,
            class,
            expr::opaque_effects(),
        )
    }

    pub(super) fn emit_opaque_stmt(&mut self, operation: String) {
        self.emit(
            InstrKind::Opaque {
                op: OpaqueOp {
                    operation,
                    call: None,
                    cost: OpaqueCost::Unknown,
                    termination: OpaqueTermination::Unknown,
                },
            },
            None,
            expr::opaque_effects(),
        );
    }

    pub(super) fn value_ty(&self, id: ValueId) -> Type {
        self.values
            .get(id.0 as usize)
            .map_or(Type::Opaque("llbc: missing value".to_owned()), |v| {
                v.ty.clone()
            })
    }

    fn fallback_span(&mut self) -> SpanInfo {
        SpanInfo {
            span: SourceSpan {
                file: ac_frontend::FileId(self.cx.file_id(u64::MAX)),
                start: Position { line: 0, column: 0 },
                end: Position { line: 0, column: 0 },
            },
            macro_origin: false,
        }
    }

    // ----- blocks / statements -----

    /// Lower an LLBC [`ac_llbc::Block`] into a fresh IR [`Block`].
    ///
    /// Temporarily swaps the instruction list and span context so nested
    /// bodies lower independently. The loop-label stack is deliberately
    /// *kept*: `break`/`continue` inside a `Switch` branch or loop body
    /// targets lexically enclosing LLBC `Loop`s, so labels must stay
    /// visible while lowering any nested block.
    fn lower_block_to(&mut self, block: &ac_llbc::Block) -> Block {
        let saved_instrs = std::mem::take(&mut self.instrs);
        let saved_cur = self.cur;
        for statement in &block.statements {
            self.lower_statement(statement);
        }
        let instrs = std::mem::replace(&mut self.instrs, saved_instrs);
        self.cur = saved_cur;
        Block::of(instrs)
    }

    /// Lower statements into the current instruction list.
    fn lower_block(&mut self, block: &ac_llbc::Block) {
        for statement in &block.statements {
            self.lower_statement(statement);
        }
    }

    fn lower_statement(&mut self, statement: &Statement) {
        self.cx.stats.statements_seen += 1;
        self.cur = self
            .cx
            .span_of(&statement.span)
            .unwrap_or_else(|| self.fallback_span());
        match &statement.kind {
            StatementKind::Known(kind) => self.lower_known(kind),
            StatementKind::Unknown(value) => {
                let name = value
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| value.as_object().and_then(|m| m.keys().next().cloned()))
                    .unwrap_or_else(|| "unknown".to_owned());
                self.emit_opaque_stmt(format!("llbc.stmt::{name}"));
            }
        }
    }

    fn lower_known(&mut self, kind: &KnownStatementKind) {
        match kind {
            KnownStatementKind::Assign(place, rvalue) => self.lower_assign(place, rvalue),
            KnownStatementKind::SetDiscriminant(..) => {
                self.emit_opaque_stmt("llbc.stmt::set_discriminant".to_owned());
            }
            KnownStatementKind::StorageLive(_)
            | KnownStatementKind::StorageDead(_)
            | KnownStatementKind::PlaceMention(_)
            | KnownStatementKind::Borrowck(_)
            | KnownStatementKind::Nop => {
                self.cx.stats.statements_elided += 1;
            }
            KnownStatementKind::Drop { place, .. } => self.lower_drop(place),
            KnownStatementKind::DropEmptyBox { place, .. } => match self.lower_place(place) {
                Some(p) => self.emit(
                    InstrKind::Drop { place: p },
                    None,
                    EffectSet::of([Effect::ExternalEffect]),
                ),
                None => self.emit_opaque_stmt("llbc.stmt::drop_empty_box".to_owned()),
            },
            KnownStatementKind::Assert {
                assert,
                on_failure,
                on_unwind: _,
            } => self.lower_assert(assert, on_failure),
            KnownStatementKind::InlineAsm { fallthrough, .. } => {
                self.emit_opaque_stmt("llbc.stmt::inline_asm".to_owned());
                if let Some(block) = fallthrough {
                    let inner = self.lower_block_to(block);
                    self.instrs.extend(inner.instrs);
                }
            }
            KnownStatementKind::Call { call, dest, .. } => self.lower_call_stmt(call, dest),
            KnownStatementKind::Switch { data, branches } => {
                self.lower_switch(data, branches);
            }
            KnownStatementKind::Loop(block) => {
                let label = Label(self.fresh_label());
                self.labels.push(label);
                let body = self.lower_block_to(block);
                self.labels.pop();
                self.emit(
                    InstrKind::Loop {
                        label: Some(label),
                        kind: LoopKind::Loop,
                        body,
                    },
                    None,
                    EffectSet::new(),
                );
            }
            KnownStatementKind::Break(n) => self.lower_jump(*n, true),
            KnownStatementKind::Continue(n) => self.lower_jump(*n, false),
            KnownStatementKind::Panic { call, .. } => {
                let (kind, ty, effects) = self.lower_call_impl(call);
                let class = expr::class_for_type(&ty);
                self.emit_value(kind, ty, class, effects);
                self.emit(
                    InstrKind::Abort {
                        kind: AbortKind::Panic,
                    },
                    None,
                    EffectSet::new(),
                );
            }
            KnownStatementKind::UnwindTerminate(..) => {
                self.emit_opaque_stmt("llbc.stmt::unwind_terminate".to_owned());
            }
            KnownStatementKind::UnwindResume => {
                self.emit_opaque_stmt("llbc.stmt::unwind_resume".to_owned());
            }
            KnownStatementKind::Return => self.lower_return(),
            KnownStatementKind::UndefinedBehavior => {
                // MIR `UndefinedBehavior` terminator: the path cannot
                // complete normally — model as a diverging abort rather
                // than an opaque op so it cannot poison cost/termination.
                self.emit(
                    InstrKind::Abort {
                        kind: AbortKind::UndefinedBehavior,
                    },
                    None,
                    EffectSet::new(),
                );
            }
        }
    }

    fn lower_assign(&mut self, place_json: &Value, rvalue_json: &Value) {
        // Lower the rvalue first so side effects precede the store, matching
        // MIR evaluation order.
        let value = self.lower_rvalue(rvalue_json);
        match self.lower_place(place_json) {
            Some(place) => self.emit(InstrKind::Store { place, value }, None, EffectSet::new()),
            None => self.emit_opaque_stmt("llbc.stmt::assign_place".to_owned()),
        }
    }

    fn lower_drop(&mut self, place_json: &Value) {
        match self.lower_place(place_json) {
            Some(place) => self.emit(
                InstrKind::Drop { place },
                None,
                EffectSet::of([Effect::ExternalEffect]),
            ),
            None => self.emit_opaque_stmt("llbc.stmt::drop_place".to_owned()),
        }
    }

    /// `Assert { cond, expected, check_kind, call }` — lowered as
    /// `if cond != expected { <panic call>; <failure terminator> }`.
    fn lower_assert(&mut self, assert: &Value, on_failure: &Value) {
        let cond_json = assert.get("cond");
        let expected = assert.get("expected").and_then(Value::as_bool);
        let call_json = assert.get("call");
        let (Some(cond_json), Some(expected), Some(call_json)) = (cond_json, expected, call_json)
        else {
            self.emit_opaque_stmt("llbc.stmt::assert".to_owned());
            return;
        };
        let Some(cond) = self.lower_operand(cond_json) else {
            self.emit_opaque_stmt("llbc.stmt::assert_cond".to_owned());
            return;
        };
        let expected_v = self.emit_value(
            InstrKind::Const {
                value: ConstValue::Bool(expected),
            },
            Type::Bool,
            ValueClass::Scalar,
            EffectSet::new(),
        );
        let ne = self.emit_value(
            InstrKind::Binary {
                op: BinaryOp::Ne,
                lhs: cond,
                rhs: expected_v,
                semantics: OpSemantics::Bool,
            },
            Type::Bool,
            ValueClass::Scalar,
            EffectSet::new(),
        );
        // Failure arm: evaluate the panic call, then diverge per
        // `on_failure` (`Panic` / `UndefinedBehavior` / `UnwindTerminate`).
        let mut failure_instrs = Vec::new();
        {
            let saved = std::mem::replace(&mut self.instrs, std::mem::take(&mut failure_instrs));
            let (kind, ty, effects) = self.lower_call_impl(call_json);
            let class = expr::class_for_type(&ty);
            self.emit_value(kind, ty, class, effects);
            match on_failure.as_str() {
                Some("Panic") => self.emit(
                    InstrKind::Abort {
                        kind: AbortKind::Panic,
                    },
                    None,
                    EffectSet::new(),
                ),
                Some("UndefinedBehavior") => self.emit(
                    InstrKind::Abort {
                        kind: AbortKind::UndefinedBehavior,
                    },
                    None,
                    EffectSet::new(),
                ),
                _ => self.emit_opaque_stmt("llbc.assert::unwind_terminate".to_owned()),
            }
            failure_instrs = std::mem::replace(&mut self.instrs, saved);
        }
        self.emit(
            InstrKind::If {
                cond: ne,
                then_block: Block::of(failure_instrs),
                else_block: None,
            },
            None,
            EffectSet::new(),
        );
    }

    fn lower_call_stmt(&mut self, call: &Value, dest: &Value) {
        let (kind, ty, effects) = self.lower_call_impl(call);
        let class = expr::class_for_type(&ty);
        let value = self.emit_value(kind, ty, class, effects);
        match self.lower_place(dest) {
            Some(place) => self.emit(InstrKind::Store { place, value }, None, EffectSet::new()),
            None => self.emit_opaque_stmt("llbc.stmt::call_dest".to_owned()),
        }
    }

    fn lower_switch(&mut self, data: &Value, branches: &[ac_llbc::Block]) {
        let Some(scrutinee) = self.lower_scrutinee(data.get("scrutinee")) else {
            self.emit_opaque_stmt("llbc.stmt::switch_scrutinee".to_owned());
            return;
        };
        // Collect (pattern, branch_index) pairs and the fallback index.
        let mut arms: Vec<(Pattern, usize)> = Vec::new();
        let mut misses = 0usize;
        if let Some(branches_json) = data.get("branches").and_then(Value::as_array) {
            for pair in branches_json {
                let Some(pair) = pair.as_array() else {
                    continue;
                };
                if pair.len() != 2 {
                    continue;
                }
                let Some(idx) = pair[1].as_u64().and_then(|n| usize::try_from(n).ok()) else {
                    continue;
                };
                arms.push((
                    types::const_expr_to_pattern(self.cx.tables, &pair[0], &mut misses),
                    idx,
                ));
            }
        }
        self.cx.stats.dedup_unresolved += misses;
        let fallback = data.get("fallback").and_then(|f| {
            if f.is_null() {
                None
            } else {
                f.as_u64().and_then(|n| usize::try_from(n).ok())
            }
        });
        // One arm per (pattern, branch) pair, in branch-table order. Each
        // pattern gets its own lowering of the target block: cloning a
        // lowered block would duplicate `produces` definitions, which IR
        // validation rejects.
        let mut match_arms: Vec<MatchArm> = Vec::new();
        for (pattern, idx) in &arms {
            if Some(*idx) == fallback {
                continue; // wildcard arm appended below
            }
            let Some(body) = branches.get(*idx).map(|b| self.lower_block_to(b)) else {
                continue;
            };
            match_arms.push(MatchArm {
                pattern: pattern.clone(),
                guard: None,
                body,
            });
        }
        if let Some(f) = fallback {
            if let Some(body) = branches.get(f).map(|b| self.lower_block_to(b)) {
                match_arms.push(MatchArm {
                    pattern: Pattern::Wildcard,
                    guard: None,
                    body,
                });
            }
        }
        if match_arms.is_empty() {
            self.emit_opaque_stmt("llbc.stmt::switch".to_owned());
            return;
        }
        self.emit(
            InstrKind::Match {
                scrutinee,
                arms: match_arms,
            },
            None,
            EffectSet::new(),
        );
    }

    fn lower_scrutinee(&mut self, scrutinee: Option<&Value>) -> Option<ValueId> {
        let scrutinee = scrutinee?;
        let Value::Object(map) = scrutinee else {
            return None;
        };
        if map.len() != 1 {
            return None;
        }
        let (key, payload) = map.iter().next()?;
        match key.as_str() {
            "Value" => self.lower_operand(payload),
            "Discriminant" => {
                let place = self.lower_place(payload)?;
                Some(self.emit_value(
                    InstrKind::Read { place },
                    Type::Int(IntTy::Isize),
                    ValueClass::Scalar,
                    EffectSet::new(),
                ))
            }
            _ => None,
        }
    }

    fn lower_jump(&mut self, n: u64, is_break: bool) {
        let depth = self.labels.len();
        let target = usize::try_from(n)
            .ok()
            .and_then(|i| depth.checked_sub(i + 1))
            .and_then(|i| self.labels.get(i).copied());
        match (target, is_break) {
            (Some(label), true) => {
                self.emit(
                    InstrKind::Break {
                        target: Some(label),
                    },
                    None,
                    EffectSet::new(),
                );
            }
            (Some(label), false) => {
                self.emit(
                    InstrKind::Continue {
                        target: Some(label),
                    },
                    None,
                    EffectSet::new(),
                );
            }
            (None, true) => self.emit_opaque_stmt("llbc.stmt::break_oob".to_owned()),
            (None, false) => self.emit_opaque_stmt("llbc.stmt::continue_oob".to_owned()),
        }
    }

    /// `Return` — read local 0 (the return place) and return it. For unit
    /// returns the value is omitted (`Return { value: None }`).
    fn lower_return(&mut self) {
        let return_ty = self
            .cx
            .sig_tys
            .get(&self.def_id)
            .cloned()
            .unwrap_or(Type::Unit);
        if return_ty == Type::Unit {
            self.emit(InstrKind::Return { value: None }, None, EffectSet::new());
            return;
        }
        let place = Place {
            root: self.frame,
            projections: vec![Projection::Field(0)],
        };
        let value = self.emit_value(
            InstrKind::Read { place },
            return_ty.clone(),
            expr::class_for_type(&return_ty),
            EffectSet::new(),
        );
        self.emit(
            InstrKind::Return { value: Some(value) },
            None,
            EffectSet::new(),
        );
    }

    fn fresh_label(&mut self) -> u32 {
        let id = self.label_counter;
        self.label_counter += 1;
        id
    }
}

fn body_kind_name(body: &Body) -> &'static str {
    match body {
        Body::Unstructured(_) => "unstructured",
        Body::TargetDispatch(_) => "target_dispatch",
        Body::Extern { .. } => "extern",
        Body::Intrinsic { .. } => "intrinsic",
        Body::Opaque => "opaque",
        Body::Missing => "missing",
        Body::Error(_) => "error",
        Body::Structured(_) => "structured",
    }
}
