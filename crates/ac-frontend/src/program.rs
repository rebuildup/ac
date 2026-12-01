//! The top-level [`Program`] container and contract validation.
//!
//! A [`Program`] is the complete input to the static resource analyzer: a set
//! of [`Function`]s (indexed by [`FunctionId`]), the [`SourceFile`] table that
//! instruction spans reference, and an optional entry point. It is produced
//! by the lowering layer (RA2-1c) from a frontend-specific IR such as LLBC
//! and consumed by the analyzer (RA2-3); neither side depends on the other's
//! schema (design doc §5, architecture.md §8).
//!
//! [`Program::validate`] checks the structural invariants the analyzer relies
//! on: schema version, in-range ids, unique definitions, def-use integrity,
//! opaque-effect hygiene, call-target resolution, break/continue scoping,
//! and span file references. It reports *all* violations rather than failing
//! fast, mirroring `ac-analysis`'s contract style.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::effects::Effect;
use crate::function::{Block, Function};
use crate::instr::{CallTarget, Instr, InstrKind, Label, MatchArm, PhiInput};
use crate::types::Type;
use crate::values::ValueOrigin;

/// Schema version of [`Program`]. Bump on any breaking shape change.
pub const PROGRAM_IR_SCHEMA_VERSION: &str = "ac-frontend.program-ir/2";

/// Identity of a function: an index into [`Program::functions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FunctionId(pub u32);

/// A source file referenced by [`crate::SourceSpan`]s.
///
/// Only the display name is carried — the IR requires source *positions*,
/// not source text (design doc §5.1: editing-grade CSTs and expansion
/// reverse-maps are out of scope).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFile {
    /// File name or path as known to the producer (e.g. the submission
    /// filename or a crate-relative path).
    pub name: String,
}

/// Identity of an external library providing resolved callees or lowered
/// functions (design doc §5.1 "ライブラリ版").
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LibraryRef {
    /// Crate/package name.
    pub name: String,
    /// Resolved version string (e.g. `"0.5.0"` or a pinned git rev).
    pub version: String,
}

/// A complete Program IR unit: the analyzer's input contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Program {
    /// Must equal [`PROGRAM_IR_SCHEMA_VERSION`].
    pub schema_version: String,
    /// The analyzed entry function, when known (e.g. `main`). Analysis may
    /// start here and walk [`CallTarget::Direct`] edges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<FunctionId>,
    /// All functions in the unit, including pruned-but-referenced library
    /// functions when the producer chose to include them.
    pub functions: Vec<Function>,
    /// Source file table; [`crate::SourceSpan::file`] indexes this vector.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<SourceFile>,
}

/// A structural contract violation found by [`Program::validate`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    /// `schema_version` does not match [`PROGRAM_IR_SCHEMA_VERSION`].
    #[error("schema_version {found:?} != {expected:?}")]
    SchemaVersionMismatch {
        /// The required version.
        expected: &'static str,
        /// The version found on the program.
        found: String,
    },
    /// `entry` points outside `functions`.
    #[error("entry function id {entry} out of range ({function_count} functions)")]
    EntryOutOfRange {
        /// The offending id.
        entry: u32,
        /// Number of functions in the program.
        function_count: usize,
    },
    /// An instruction span references a file outside `files`.
    #[error("function {function}: span references file {file} but program has {file_count} files")]
    SpanFileOutOfRange {
        /// Function containing the instruction.
        function: String,
        /// Offending file id.
        file: u32,
        /// Number of files in the program.
        file_count: usize,
    },
    /// A [`ValueId`] is outside the function's value table.
    #[error(
        "function {function}: value id {value} out of range ({value_count} values) at {location}"
    )]
    ValueOutOfRange {
        /// Function containing the reference.
        function: String,
        /// Offending value id.
        value: u32,
        /// Size of the value table.
        value_count: usize,
        /// Where the reference occurs.
        location: String,
    },
    /// Two definitions claim the same `ValueId` — or an instruction produces
    /// a parameter-bound id.
    #[error("function {function}: duplicate definition of value {value} at {location}")]
    DuplicateDefinition {
        /// Function containing the duplicate.
        function: String,
        /// The doubly-defined value id.
        value: u32,
        /// Where the second definition occurs.
        location: String,
    },
    /// A value-table entry has `Instruction` origin but no instruction
    /// produces it.
    #[error("function {function}: value {value} has instruction origin but is never produced")]
    UnproducedValue {
        /// Function owning the value table.
        function: String,
        /// The orphaned value-table index.
        value: usize,
    },
    /// A value-table entry has `Param` origin but no parameter binds it.
    #[error(
        "function {function}: value {value} has param origin but is not bound by any parameter"
    )]
    UnboundParamValue {
        /// Function owning the value table.
        function: String,
        /// The unbound value-table index.
        value: usize,
    },
    /// A parameter binds a value whose origin is not `Param`, or whose
    /// recorded parameter index differs.
    #[error(
        "function {function}: parameter binds value {value} with mismatched origin at {location}"
    )]
    ParamOriginMismatch {
        /// Function containing the parameter.
        function: String,
        /// The parameter's value id.
        value: u32,
        /// Where the parameter occurs.
        location: String,
    },
    /// Two parameters bind the same `ValueId`.
    #[error("function {function}: parameter value {value} bound more than once at {location}")]
    DuplicateParam {
        /// Function containing the parameters.
        function: String,
        /// The doubly-bound value id.
        value: u32,
        /// Where the duplicate occurs.
        location: String,
    },
    /// [`Effect::Unknown`] appears on a non-[`InstrKind::Opaque`]
    /// instruction.
    #[error("function {function}: Effect::Unknown on non-opaque instruction at {location}")]
    UnknownEffectOnKnownOp {
        /// Function containing the instruction.
        function: String,
        /// Where the instruction occurs.
        location: String,
    },
    /// An [`InstrKind::Opaque`] declares an empty effect set — the contract
    /// requires at least one (typically `Unknown`) effect.
    #[error("function {function}: opaque instruction at {location} declares no effects")]
    EmptyOpaqueEffects {
        /// Function containing the instruction.
        function: String,
        /// Where the instruction occurs.
        location: String,
    },
    /// A [`CallTarget::Direct`] points outside `functions`.
    #[error(
        "function {function}: call target function {target} out of range ({function_count} functions) at {location}"
    )]
    CallTargetOutOfRange {
        /// Function containing the call.
        function: String,
        /// Offending function id.
        target: u32,
        /// Number of functions in the program.
        function_count: usize,
        /// Where the call occurs.
        location: String,
    },
    /// `break`/`continue` has no matching enclosing loop label.
    #[error(
        "function {function}: break/continue target {target:?} has no enclosing loop at {location}"
    )]
    BreakTargetOutOfScope {
        /// Function containing the instruction.
        function: String,
        /// Requested label (`None` = innermost).
        target: Option<u32>,
        /// Where the instruction occurs.
        location: String,
    },
    /// A `return` value's type disagrees with the signature return type.
    /// Skipped when either side is [`Type::Opaque`].
    #[error(
        "function {function}: return value type does not match signature return type at {location}"
    )]
    ReturnTypeMismatch {
        /// Function containing the return.
        function: String,
        /// Where the return occurs.
        location: String,
    },
    /// A [`InstrKind::Phi`] has no inputs or repeats an edge.
    #[error("function {function}: phi at {location} has empty or duplicate inputs")]
    InvalidPhi {
        /// Function containing the phi.
        function: String,
        /// Where the phi occurs.
        location: String,
    },
    /// A [`InstrKind::Match`] has no arms.
    #[error("function {function}: match at {location} has no arms")]
    EmptyMatch {
        /// Function containing the match.
        function: String,
        /// Where the match occurs.
        location: String,
    },
    /// `produces` is set on an instruction kind that cannot yield a value.
    #[error("function {function}: `produces` on non-value instruction kind at {location}")]
    ProducesOnNonValueKind {
        /// Function containing the instruction.
        function: String,
        /// Where the instruction occurs.
        location: String,
    },
}

impl Program {
    /// Checks the structural invariants described in the module docs.
    ///
    /// Returns every violation found; an empty `Ok` means the program may be
    /// handed to the analyzer.
    ///
    /// # Errors
    ///
    /// Returns all violated invariants as [`ValidationError`]s.
    pub fn validate(&self) -> Result<(), Vec<ValidationError>> {
        let mut checker = Checker {
            program: self,
            errors: Vec::new(),
        };
        checker.run();
        if checker.errors.is_empty() {
            Ok(())
        } else {
            Err(checker.errors)
        }
    }
}

/// Validation walker carrying shared context.
struct Checker<'a> {
    program: &'a Program,
    errors: Vec<ValidationError>,
}

impl Checker<'_> {
    fn run(&mut self) {
        let program = self.program;

        if program.schema_version != PROGRAM_IR_SCHEMA_VERSION {
            self.errors.push(ValidationError::SchemaVersionMismatch {
                expected: PROGRAM_IR_SCHEMA_VERSION,
                found: program.schema_version.clone(),
            });
        }

        if let Some(entry) = program.entry {
            if entry.0 as usize >= program.functions.len() {
                self.errors.push(ValidationError::EntryOutOfRange {
                    entry: entry.0,
                    function_count: program.functions.len(),
                });
            }
        }

        for function in &program.functions {
            self.check_function(function);
        }
    }

    fn check_function(&mut self, function: &Function) {
        let value_count = function.values.len();

        // Parameter binding integrity: each param binds an in-range,
        // Param-origin value exactly once, with matching index. Sets hold
        // value-table indices (`usize`) to avoid id/width casts.
        let mut param_ids: BTreeSet<usize> = BTreeSet::new();
        for (index, param) in function.signature.params.iter().enumerate() {
            let location = format!("params[{index}]");
            let id = param.value.0;
            if id as usize >= value_count {
                self.value_out_of_range(function, id, value_count, &location);
                continue;
            }
            if !param_ids.insert(id as usize) {
                self.errors.push(ValidationError::DuplicateParam {
                    function: function.name.clone(),
                    value: id,
                    location: location.clone(),
                });
            }
            let expected = ValueOrigin::Param { index };
            if function.values[id as usize].origin != expected {
                self.errors.push(ValidationError::ParamOriginMismatch {
                    function: function.name.clone(),
                    value: id,
                    location,
                });
            }
        }

        // Every Param-origin entry must be bound by a parameter.
        for (id, info) in function.values.iter().enumerate() {
            if matches!(info.origin, ValueOrigin::Param { .. }) && !param_ids.contains(&id) {
                self.errors.push(ValidationError::UnboundParamValue {
                    function: function.name.clone(),
                    value: id,
                });
            }
        }

        // Walk the body, collecting produced ids and checking uses. `labels`
        // is the stack of enclosing loop labels (`None` = anonymous loop).
        let mut produced: BTreeSet<usize> = BTreeSet::new();
        let mut labels: Vec<Option<Label>> = Vec::new();
        self.check_block(function, &function.body, "body", &mut produced, &mut labels);

        // Every Instruction-origin entry must be produced exactly once.
        for (id, info) in function.values.iter().enumerate() {
            if matches!(info.origin, ValueOrigin::Instruction) && !produced.contains(&id) {
                self.errors.push(ValidationError::UnproducedValue {
                    function: function.name.clone(),
                    value: id,
                });
            }
        }
    }

    fn check_block(
        &mut self,
        function: &Function,
        block: &Block,
        location: &str,
        produced: &mut BTreeSet<usize>,
        labels: &mut Vec<Option<Label>>,
    ) {
        for (index, instr) in block.instrs.iter().enumerate() {
            let here = format!("{location}[{index}]");
            self.check_instr(function, instr, &here, produced, labels);
        }
    }

    fn check_instr(
        &mut self,
        function: &Function,
        instr: &Instr,
        location: &str,
        produced: &mut BTreeSet<usize>,
        labels: &mut Vec<Option<Label>>,
    ) {
        self.check_span(function, instr);
        self.check_produces(function, instr, location, produced);
        self.check_uses(function, instr, location);
        self.check_effects(function, instr, location);
        self.check_kind(function, instr, location, produced, labels);
    }

    fn check_span(&mut self, function: &Function, instr: &Instr) {
        let file_id = instr.span.file.0;
        if file_id as usize >= self.program.files.len() {
            self.errors.push(ValidationError::SpanFileOutOfRange {
                function: function.name.clone(),
                file: file_id,
                file_count: self.program.files.len(),
            });
        }
    }

    fn check_produces(
        &mut self,
        function: &Function,
        instr: &Instr,
        location: &str,
        produced: &mut BTreeSet<usize>,
    ) {
        let Some(produced_id) = instr.produces else {
            return;
        };
        let id = produced_id.0;
        let value_count = function.values.len();
        if id as usize >= value_count {
            self.value_out_of_range(function, id, value_count, location);
        } else {
            let info = &function.values[id as usize];
            if !produced.insert(id as usize) || info.origin != ValueOrigin::Instruction {
                self.errors.push(ValidationError::DuplicateDefinition {
                    function: function.name.clone(),
                    value: id,
                    location: location.to_owned(),
                });
            }
        }
        if !kind_may_produce(&instr.kind) {
            self.errors.push(ValidationError::ProducesOnNonValueKind {
                function: function.name.clone(),
                location: location.to_owned(),
            });
        }
    }

    fn check_uses(&mut self, function: &Function, instr: &Instr, location: &str) {
        for used in instr.used_values() {
            let id = used.0;
            if id as usize >= function.values.len() {
                self.value_out_of_range(function, id, function.values.len(), location);
            }
        }
    }

    fn check_effects(&mut self, function: &Function, instr: &Instr, location: &str) {
        // Effect hygiene: Unknown effects only on Opaque; Opaque must
        // declare at least one effect.
        let is_opaque = matches!(instr.kind, InstrKind::Opaque { .. });
        if instr.effects.contains(Effect::Unknown) && !is_opaque {
            self.errors.push(ValidationError::UnknownEffectOnKnownOp {
                function: function.name.clone(),
                location: location.to_owned(),
            });
        }
        if is_opaque && instr.effects.is_empty() {
            self.errors.push(ValidationError::EmptyOpaqueEffects {
                function: function.name.clone(),
                location: location.to_owned(),
            });
        }
    }

    fn check_kind(
        &mut self,
        function: &Function,
        instr: &Instr,
        location: &str,
        produced: &mut BTreeSet<usize>,
        labels: &mut Vec<Option<Label>>,
    ) {
        match &instr.kind {
            InstrKind::Call { target, .. } => self.check_call_target(function, target, location),
            InstrKind::Opaque { op } => {
                if let Some(call) = &op.call {
                    self.check_call_target(function, &call.target, location);
                }
            }
            InstrKind::If {
                then_block,
                else_block,
                ..
            } => self.check_if(
                function,
                then_block,
                else_block.as_ref(),
                location,
                produced,
                labels,
            ),
            InstrKind::Loop { label, body, .. } => {
                labels.push(*label);
                self.check_block(
                    function,
                    body,
                    &format!("{location}.body"),
                    produced,
                    labels,
                );
                labels.pop();
            }
            InstrKind::Phi { inputs } => self.check_phi(function, inputs, location),
            InstrKind::Match { arms, .. } => {
                self.check_match(function, arms, location, produced, labels);
            }
            InstrKind::Break { target } | InstrKind::Continue { target } => {
                self.check_jump_target(function, *target, labels, location);
            }
            InstrKind::Return {
                value: Some(value_id),
            } => self.check_return_type(function, *value_id, location),
            _ => {}
        }
    }

    fn check_if(
        &mut self,
        function: &Function,
        then_block: &Block,
        else_block: Option<&Block>,
        location: &str,
        produced: &mut BTreeSet<usize>,
        labels: &mut Vec<Option<Label>>,
    ) {
        self.check_block(
            function,
            then_block,
            &format!("{location}.then"),
            produced,
            labels,
        );
        if let Some(else_block) = else_block {
            self.check_block(
                function,
                else_block,
                &format!("{location}.else"),
                produced,
                labels,
            );
        }
    }

    fn check_phi(&mut self, function: &Function, inputs: &[PhiInput], location: &str) {
        let mut edges = BTreeSet::new();
        let valid = !inputs.is_empty() && inputs.iter().all(|input| edges.insert(input.edge));
        if !valid {
            self.errors.push(ValidationError::InvalidPhi {
                function: function.name.clone(),
                location: location.to_owned(),
            });
        }
    }

    fn check_match(
        &mut self,
        function: &Function,
        arms: &[MatchArm],
        location: &str,
        produced: &mut BTreeSet<usize>,
        labels: &mut Vec<Option<Label>>,
    ) {
        if arms.is_empty() {
            self.errors.push(ValidationError::EmptyMatch {
                function: function.name.clone(),
                location: location.to_owned(),
            });
        }
        for (arm_index, arm) in arms.iter().enumerate() {
            self.check_block(
                function,
                &arm.body,
                &format!("{location}.arm[{arm_index}]"),
                produced,
                labels,
            );
        }
    }

    fn check_jump_target(
        &mut self,
        function: &Function,
        target: Option<Label>,
        labels: &[Option<Label>],
        location: &str,
    ) {
        let found = match target {
            None => !labels.is_empty(),
            Some(label) => labels.contains(&Some(label)),
        };
        if !found {
            self.errors.push(ValidationError::BreakTargetOutOfScope {
                function: function.name.clone(),
                target: target.map(|l| l.0),
                location: location.to_owned(),
            });
        }
    }

    fn check_return_type(&mut self, function: &Function, value_id: crate::ValueId, location: &str) {
        let id = value_id.0 as usize;
        if id < function.values.len() {
            let ty = &function.values[id].ty;
            if !types_may_match(ty, &function.signature.return_ty) {
                self.errors.push(ValidationError::ReturnTypeMismatch {
                    function: function.name.clone(),
                    location: location.to_owned(),
                });
            }
        }
    }

    fn check_call_target(&mut self, function: &Function, target: &CallTarget, location: &str) {
        if let CallTarget::Direct { function: id } = target {
            if id.0 as usize >= self.program.functions.len() {
                self.errors.push(ValidationError::CallTargetOutOfRange {
                    function: function.name.clone(),
                    target: id.0,
                    function_count: self.program.functions.len(),
                    location: location.to_owned(),
                });
            }
        }
    }

    fn value_out_of_range(
        &mut self,
        function: &Function,
        value: u32,
        value_count: usize,
        location: &str,
    ) {
        self.errors.push(ValidationError::ValueOutOfRange {
            function: function.name.clone(),
            value,
            value_count,
            location: location.to_owned(),
        });
    }
}

/// Instruction kinds that may legitimately set `produces`.
fn kind_may_produce(kind: &InstrKind) -> bool {
    matches!(
        kind,
        InstrKind::Const { .. }
            | InstrKind::Unary { .. }
            | InstrKind::Binary { .. }
            | InstrKind::Cast { .. }
            | InstrKind::Aggregate { .. }
            | InstrKind::Project { .. }
            | InstrKind::Ref { .. }
            | InstrKind::Read { .. }
            | InstrKind::Call { .. }
            | InstrKind::Phi { .. }
            | InstrKind::Opaque { .. }
    )
}

/// Shallow type compatibility for return checking: exact match, or either
/// side opaque (unresolved types never produce a hard mismatch).
fn types_may_match(a: &Type, b: &Type) -> bool {
    a == b || matches!(a, Type::Opaque(_)) || matches!(b, Type::Opaque(_))
}
