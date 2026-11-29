//! Instructions: the typed operation vocabulary of the Program IR.
//!
//! # Representation choice: structured blocks, not a flat CFG
//!
//! The IR is a **structured statement tree** — [`Block`]s nested inside
//! [`InstrKind::If`]/[`InstrKind::Loop`]/[`InstrKind::Match`] — rather than a
//! basic-block CFG with explicit branch edges. Rationale (recorded per issue
//! #195's "equivalent structured representation" allowance):
//!
//! - The chosen frontend (Charon/LLBC, ADR-0009 D-2) emits *structured*
//!   bodies (`Loop`/`Switch`/`Break`/`Call`/`Assign`, spike #188 §5), so a
//!   structured IR makes RA2-1c lowering lossless — no CFG reconstruction,
//!   no invented block ids, no span splitting.
//! - Non-local control that structured Rust actually has — `break`/`continue`
//!   to labeled loops, early `return`, `?`-desugared branches — is
//!   representable directly via [`Label`]ed loops and [`InstrKind::Return`].
//!   There is no `goto` in the source language, so nothing is lost.
//! - The resource analyzer (RA2-3) can rebuild a CFG or run a structural
//!   recursion when it needs one; keeping structure preserves loop nesting,
//!   which is exactly what loop-bound reasoning consumes.
//!
//! # Opaque contract
//!
//! [`InstrKind::Opaque`] is the escape hatch for unrecognized instructions
//! and calls (design doc §5.1). It carries an [`OpaqueOp`] whose
//! [`OpaqueCost`] and [`OpaqueTermination`] have **no unconditional finite
//! variant**: `Unknown` means "no claim", and `Assumed` pins the claim to a
//! named assumption that must be discharged elsewhere (e.g. an
//! `ac-analysis` assumption ledger entry). It is therefore impossible to
//! represent — and accidentally derive — a finite upper bound or termination
//! proof across an opaque effect without an explicit, inspectable assumption.
//!
//! # Def-use
//!
//! Value-producing instructions set [`Instr::produces`] to a fresh
//! [`ValueId`]; every operand is a [`ValueId`] (see [`Instr::used_values`]).
//! [`crate::Program::validate`] enforces that produced ids are unique,
//! in-range, and that `Instruction`-origin [`crate::ValueInfo`] entries are
//! each produced exactly once.

use serde::{Deserialize, Serialize};

use crate::effects::EffectSet;
use crate::function::Block;
use crate::ops::{AggregateKind, BinaryOp, ConstValue, Pattern, Projection, UnaryOp};
use crate::semantics::{CastSemantics, OpSemantics};
use crate::span::SourceSpan;
use crate::types::Type;
use crate::values::ValueId;

/// A loop label target for `break`/`continue` (Rust `'label` syntax).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Label(pub u32);

/// A memory location: an SSA root plus projection steps.
///
/// `root` is a [`ValueId`] — typically a reference, aggregate, or allocation
/// handle. Projections navigate into it: fields, indices, dereferences.
/// Places are *not* values: they name storage, and are consumed by
/// [`InstrKind::Read`]/[`InstrKind::Store`]/[`InstrKind::Drop`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// The SSA value the place is rooted at.
    pub root: ValueId,
    /// Projection steps applied to `root`, outermost last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projections: Vec<Projection>,
}

impl Place {
    /// A place rooted directly at `root` with no projections.
    #[must_use]
    pub fn rooted(root: ValueId) -> Self {
        Self {
            root,
            projections: Vec::new(),
        }
    }
}

/// The resolved (or explicitly unresolved) target of a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CallTarget {
    /// A callee resolved to a function inside [`crate::Program::functions`].
    Direct {
        /// The resolved function.
        function: crate::program::FunctionId,
    },
    /// A callee resolved outside the lowered unit — standard library, other
    /// crates, or functions pruned by reachability. `path` is the resolved
    /// def path; `library` pins the providing crate name/version when known
    /// (design doc §5.1 "ライブラリ版").
    External {
        /// Resolved def path of the callee.
        path: String,
        /// Providing library identity, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        library: Option<crate::program::LibraryRef>,
    },
    /// An indirect or unresolved call (fn pointer, dynamic dispatch,
    /// unresolvable path). The analyzer must treat the call through its
    /// recorded [`EffectSet`] and must not assume a specific callee.
    Dynamic,
}

/// Cost claim attached to an [`InstrKind::Opaque`] operation.
///
/// There is deliberately **no variant carrying a bare finite number**. A
/// finite cost is only expressible as [`OpaqueCost::Assumed`], which binds it
/// to a named assumption that an assumption ledger (e.g. `ac-analysis`)
/// must discharge before the bound can be used. `Unknown` asserts nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OpaqueCost {
    /// No cost information. The operation may cost anything — including
    /// unboundedly much or non-terminatingly; analyzers must not derive a
    /// finite upper bound from this instruction alone.
    Unknown,
    /// A cost claim that holds only under the named assumption.
    ///
    /// `assumption` identifies the assumption record (stable id in the
    /// assumption ledger) that justifies treating the cost as bounded. The
    /// IR itself carries no number: the bound lives in the assumption.
    Assumed {
        /// Assumption identifier resolving the cost claim.
        assumption: String,
    },
}

impl OpaqueCost {
    /// Whether this cost claim is finite *without* any external assumption.
    /// Always `false` by construction — the type has no unconditional finite
    /// variant.
    #[must_use]
    pub const fn is_unconditionally_finite(&self) -> bool {
        false
    }
}

/// Termination claim attached to an [`InstrKind::Opaque`] operation.
///
/// Mirrors [`OpaqueCost`]: no unconditional "terminates" variant exists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OpaqueTermination {
    /// Termination is unknown; the operation may diverge. Bounds derived
    /// across this instruction cover only executions that do terminate.
    Unknown,
    /// Termination holds only under the named assumption.
    Assumed {
        /// Assumption identifier justifying termination.
        assumption: String,
    },
}

impl OpaqueTermination {
    /// Whether termination is guaranteed *without* any external assumption.
    /// Always `false` by construction.
    #[must_use]
    pub const fn is_unconditionally_terminating(&self) -> bool {
        false
    }
}

/// Call information embedded in an [`OpaqueOp`] when the unrecognized
/// operation is (or contains) a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpaqueCall {
    /// What is known about the callee.
    pub target: CallTarget,
    /// Argument values passed to the call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<ValueId>,
}

/// Payload of [`InstrKind::Opaque`]: an operation the IR cannot classify.
///
/// The contract (design doc §5.1, issue #195):
///
/// - Side effects live on [`Instr::effects`] like every other instruction —
///   typically including [`crate::Effect::Unknown`] — and must be **non-empty**
///   for opaque instructions (enforced by [`crate::Program::validate`]).
/// - `cost`/`termination` carry no unconditional finite/terminating claim
///   (see [`OpaqueCost`]/[`OpaqueTermination`]).
/// - The analyzer keeps analyzing everything else; the opaque instruction
///   contributes unknown effect and unknown cost to whatever it feeds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpaqueOp {
    /// Producer-stable identifier of the unrecognized operation — e.g. the
    /// LLBC opcode name, demangled symbol, or `"unsupported:<kind>"`. Used
    /// for diagnostics and for matching audited opaque patterns later.
    pub operation: String,
    /// Call details when the opaque operation is a call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<OpaqueCall>,
    /// Cost claim — never an unconditional finite number.
    pub cost: OpaqueCost,
    /// Termination claim — never unconditional.
    pub termination: OpaqueTermination,
}

/// Loop flavor for [`InstrKind::Loop`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LoopKind {
    /// `while cond { body }` — `cond` is re-evaluated before each iteration
    /// and must be `bool`-typed. Exits via condition or `break`.
    While {
        /// Loop condition value.
        cond: ValueId,
    },
    /// `loop { body }` — infinite until `break`. Used for `loop {}` and as
    /// the lowering target for `for` loops (iterator `next` becomes an
    /// explicit call inside the body).
    Loop,
}

/// One arm of [`InstrKind::Match`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchArm {
    /// The pattern matched against the scrutinee.
    pub pattern: Pattern,
    /// Optional guard (`if` clause); when present it must be `bool`-typed and
    /// is evaluated after the pattern matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<ValueId>,
    /// Arm body, executed when the pattern (and guard) match.
    pub body: Block,
}

/// Which control-flow predecessor a [`PhiInput`] value arrives from.
///
/// The edge vocabulary mirrors the structured control instructions: loop
/// headers merge the pre-loop edge with the back edge; `if`/`match` joins
/// merge per-arm edges. Producers place φ-instructions at merge points —
/// leading a [`Block`] that is a loop body, or immediately following the
/// merging [`InstrKind::If`]/[`InstrKind::Match`] in the same block — and
/// the analyzer relies on that placement convention (see module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PhiEdge {
    /// Loop header: value coming from before the loop (pre-header).
    LoopEntry,
    /// Loop header: value coming around the back edge.
    LoopBackedge,
    /// `if` join: value produced on the `then` path.
    Then,
    /// `if` join: value produced on the `else`/fallthrough path.
    Else,
    /// `match` join: value produced by arm `i` (arm index).
    Arm(u32),
}

/// One incoming value of a [`InstrKind::Phi`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhiInput {
    /// The value arriving on this edge.
    pub value: ValueId,
    /// Which predecessor edge it arrives from.
    pub edge: PhiEdge,
}

/// How an [`InstrKind::Abort`] diverges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbortKind {
    /// `panic!`/`unwrap`/`expect`-style unwinding divergence. The panic
    /// machinery itself is an effect recorded on the instruction.
    Panic,
    /// Process-level abort (`std::process::abort`, `abort()` FFI).
    Abort,
    /// Reaching statically-undefined behavior (MIR `UndefinedBehavior`
    /// terminator / uninhabited match fallback). The path cannot complete
    /// normally; analyzers treat it like other non-returning exits.
    UndefinedBehavior,
}

/// A single IR instruction.
///
/// Shared per-instruction metadata (`span`, `macro_origin`, `produces`,
/// `effects`) lives on the struct; the operation-specific payload is
/// [`Instr::kind`]. Instructions are the only definition sites for values:
/// `produces` is `Some` exactly for value-producing kinds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Instr {
    /// Source span for diagnostics (design doc §5.1 "ソース範囲").
    pub span: SourceSpan,
    /// Whether this instruction originates from macro expansion.
    #[serde(default)]
    pub macro_origin: bool,
    /// The fresh [`ValueId`] this instruction defines, if any. Must be
    /// unique across the function and refer to an
    /// [`crate::ValueOrigin::Instruction`] entry in the value table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub produces: Option<ValueId>,
    /// May-effects of the instruction. Pure instructions carry an empty set;
    /// [`crate::Effect::Unknown`] is only valid on [`InstrKind::Opaque`]
    /// (enforced by validation).
    #[serde(default, skip_serializing_if = "EffectSet::is_empty")]
    pub effects: EffectSet,
    /// The operation performed.
    #[serde(flatten)]
    pub kind: InstrKind,
}

/// The operation payload of an [`Instr`].
///
/// Serializes internally tagged on `"operation"` for readable snapshots, e.g.
/// `{"operation":"binary","op":"add",...}` — the tag name avoids colliding
/// with the `op` payload fields carried by several variants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum InstrKind {
    /// A constant value.
    Const {
        /// The constant.
        value: ConstValue,
    },
    /// Unary operation (`-x`, `!x`).
    Unary {
        /// Operator kind.
        op: UnaryOp,
        /// Operand.
        operand: ValueId,
        /// Operation semantics (integer width/sign/overflow or float/bool).
        semantics: OpSemantics,
    },
    /// Binary operation (`a + b`, `a < b`, bitwise ops, shifts).
    Binary {
        /// Operator kind.
        op: BinaryOp,
        /// Left operand.
        lhs: ValueId,
        /// Right operand.
        rhs: ValueId,
        /// Operation semantics.
        semantics: OpSemantics,
    },
    /// Type cast (`x as T`).
    Cast {
        /// Operand.
        operand: ValueId,
        /// Target type.
        to: Type,
        /// Cast meaning (int/float/pointer conversion family).
        semantics: CastSemantics,
    },
    /// Aggregate construction: tuple, nominal struct/enum variant, or array.
    Aggregate {
        /// What is constructed.
        kind: AggregateKind,
        /// Element/field values in order.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fields: Vec<ValueId>,
    },
    /// Field/index/deref projection producing a value (pure: reads through
    /// immutable structure). Memory reads with effects use
    /// [`InstrKind::Read`] instead.
    Project {
        /// Base value (aggregate or reference).
        base: ValueId,
        /// Single projection step.
        projection: Projection,
    },
    /// Take the address of a [`Place`], producing a reference-typed
    /// value (Rust `&place` / `&mut place`). Pure: it observes no memory
    /// and writes nothing, but the produced value aliases `place` —
    /// stores through it (via [`Projection::Deref`] places or reference
    /// arguments) must be tracked by the analyzer's alias model.
    Ref {
        /// Location whose address is taken.
        place: Place,
    },
    /// Read a value out of a [`Place`]. May carry memory-model effects the
    /// analyzer refines (e.g. reading through a reference observes prior
    /// stores).
    Read {
        /// Location to read.
        place: Place,
    },
    /// Write `value` into `place`.
    Store {
        /// Location to write.
        place: Place,
        /// Value written.
        value: ValueId,
    },
    /// Function call. Produces the callee's return value (`()`-typed when the
    /// callee returns unit). Effects come from the call target's contract;
    /// unresolved/dynamic targets must carry conservative effects.
    Call {
        /// Resolved or explicitly unresolved callee.
        target: CallTarget,
        /// Argument values in parameter order.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<ValueId>,
    },
    /// Drop a place's value at end of scope (Rust `Drop` glue). Carries the
    /// effect of running the type's `Drop` impl, if any — producers should
    /// record [`crate::Effect::ExternalEffect`] when the drop glue is not
    /// analyzed.
    Drop {
        /// Location whose value is dropped.
        place: Place,
    },
    /// Conditional branch with structured arms.
    If {
        /// Condition; must be `bool`-typed.
        cond: ValueId,
        /// Taken when `cond` is true.
        then_block: Block,
        /// Taken when `cond` is false (`else` absent = empty).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        else_block: Option<Block>,
    },
    /// Loop with structured body. `break`/`continue` target this loop via
    /// [`InstrKind::Break`]/[`InstrKind::Continue`].
    Loop {
        /// Optional label for `break 'label`/`continue 'label`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<Label>,
        /// Loop flavor (while-condition or infinite).
        kind: LoopKind,
        /// Loop body.
        body: Block,
    },
    /// Pattern match (Rust `match` / lowered `switch`).
    Match {
        /// Value matched against arm patterns.
        scrutinee: ValueId,
        /// Arms in source order; first matching arm (with guard) wins.
        arms: Vec<MatchArm>,
    },
    /// `break` — exit the innermost enclosing loop, or the loop named by
    /// `target`. Diverges from the current block; produces no value.
    Break {
        /// Target loop label; `None` = innermost enclosing loop.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<Label>,
    },
    /// `continue` — next iteration of the innermost enclosing loop, or the
    /// loop named by `target`.
    Continue {
        /// Target loop label; `None` = innermost enclosing loop.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<Label>,
    },
    /// φ-node: merges values from different control-flow predecessors into
    /// one SSA value. This is what makes loop-carried and join values true
    /// SSA — without it, a `ValueId` used inside a loop could not name both
    /// the entry and back-edge bindings unambiguously.
    ///
    /// Placement convention (producer contract): φ-instructions appear only
    /// at merge points — as leading instructions of a [`Block`] that is a
    /// loop body (loop header), or immediately after the
    /// [`InstrKind::If`]/[`InstrKind::Match`] they merge in the same block.
    /// Edges must be unique within one φ-node.
    Phi {
        /// Incoming values, one per predecessor edge.
        inputs: Vec<PhiInput>,
    },
    /// `return` — exits the function, optionally yielding `value`.
    Return {
        /// Returned value; `None` for unit return.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<ValueId>,
    },
    /// Diverging abort: panic unwind or process abort. Never produces a
    /// value and never falls through.
    Abort {
        /// Divergence kind.
        kind: AbortKind,
    },
    /// An instruction or call the IR cannot classify (design doc §5.1
    /// `Opaque`). Carries unknown side effects and an unknown/assumed cost;
    /// see [`OpaqueOp`] for the no-unconditional-finite-bound contract.
    Opaque {
        /// Opaque operation payload.
        op: OpaqueOp,
    },
}

impl Instr {
    /// All [`ValueId`]s this instruction *uses* (reads) — operands, call
    /// arguments, place roots and index projections, conditions, scrutinees.
    /// Does not include `produces` (the definition) and does not recurse into
    /// nested blocks; callers walking a [`Block`] handle recursion.
    ///
    /// Pattern bindings carry no `ValueId`s (see [`Pattern`] docs), so match
    /// arms contribute only `scrutinee`/`guard` uses here.
    #[must_use]
    pub fn used_values(&self) -> Vec<ValueId> {
        let mut uses = Vec::new();
        let mut place = |p: &Place| {
            uses.push(p.root);
            for projection in &p.projections {
                if let Projection::Index(index) = projection {
                    uses.push(*index);
                }
            }
        };
        match &self.kind {
            InstrKind::Unary { operand, .. } | InstrKind::Cast { operand, .. } => {
                uses.push(*operand);
            }
            InstrKind::Binary { lhs, rhs, .. } => {
                uses.push(*lhs);
                uses.push(*rhs);
            }
            InstrKind::Aggregate { fields, .. } => uses.extend(fields.iter().copied()),
            InstrKind::Project { base, projection } => {
                uses.push(*base);
                if let Projection::Index(index) = projection {
                    uses.push(*index);
                }
            }
            InstrKind::Ref { place: p }
            | InstrKind::Read { place: p }
            | InstrKind::Drop { place: p } => place(p),
            InstrKind::Store { place: p, value } => {
                place(p);
                uses.push(*value);
            }
            InstrKind::Call { args, .. } => uses.extend(args.iter().copied()),
            InstrKind::If { cond, .. }
            | InstrKind::Loop {
                kind: LoopKind::While { cond },
                ..
            } => uses.push(*cond),
            InstrKind::Match { scrutinee, arms } => {
                uses.push(*scrutinee);
                uses.extend(arms.iter().filter_map(|arm| arm.guard));
            }
            InstrKind::Phi { inputs } => uses.extend(inputs.iter().map(|i| i.value)),
            InstrKind::Return { value } => uses.extend(value.iter().copied()),
            InstrKind::Const { .. }
            | InstrKind::Loop {
                kind: LoopKind::Loop,
                ..
            }
            | InstrKind::Break { .. }
            | InstrKind::Continue { .. }
            | InstrKind::Abort { .. } => {}
            InstrKind::Opaque { op } => {
                if let Some(call) = &op.call {
                    uses.extend(call.args.iter().copied());
                }
            }
        }
        uses
    }

    /// Whether this instruction's kind is [`InstrKind::Opaque`].
    #[must_use]
    pub fn is_opaque(&self) -> bool {
        matches!(self.kind, InstrKind::Opaque { .. })
    }
}

/// Union of all [`Effect`]s declared in a [`Block`], recursing into nested
/// control regions — helper for analyzers summarizing a function's effect
/// surface. Note this unions *declared* effects only; it does not evaluate
/// reachability.
#[must_use]
pub fn block_effects(block: &Block) -> EffectSet {
    fn collect(instrs: &[Instr], out: &mut EffectSet) {
        for instr in instrs {
            for effect in instr.effects.iter() {
                out.insert(effect);
            }
            match &instr.kind {
                InstrKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    collect(&then_block.instrs, out);
                    if let Some(else_block) = else_block {
                        collect(&else_block.instrs, out);
                    }
                }
                InstrKind::Loop { body, .. } => collect(&body.instrs, out),
                InstrKind::Match { arms, .. } => {
                    for arm in arms {
                        collect(&arm.body.instrs, out);
                    }
                }
                _ => {}
            }
        }
    }
    let mut effects = EffectSet::new();
    collect(&block.instrs, &mut effects);
    effects
}
