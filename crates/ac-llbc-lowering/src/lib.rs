//! LLBC (Charon) to Program IR (`ac-frontend`) lowering (RA2-1c).
//!
//! This crate is the lowering layer between [`ac_llbc`] deserialization and
//! the [`ac_frontend`] Program IR consumed by the static resource analyzer.
//! It lives in its own crate because `ac-frontend` deliberately does not
//! depend on `ac-llbc` (the IR crate must stay decoupled from any one
//! frontend input format), while `ac-llbc` performs no lowering.
//!
//! # Policies
//!
//! * **Dedup resolution.** Charon serializes hash-consed values
//!   (`Ty`, `ConstantExpr`, `SerializedSpan`, `TraitRef`, `SizeExpr`,
//!   `InhabitedPredicate`) through `SerDedup`: a first-seen `{"Value":[id,
//!   payload]}` followed by `{"Deduplicated":id}` back-references, with
//!   `{"Untagged":payload}` when no dedup state is active. `ac-llbc` keeps
//!   the wire shape (`Dedup<T>` / raw `serde_json::Value`); this crate
//!   resolves ids by replaying first-seen order per Rust type. The
//!   per-type tables are built by a single generic scan of the raw JSON
//!   document, classifying each dedup payload by its shape (`TyKind` objects,
//!   `ConstantExpr` tuples, span objects). See [`dedup`].
//! * **Monomorphization.** Charon's default output keeps generic
//!   declarations polymorphic: `fn id<T>` is emitted once and call sites
//!   carry instantiated `GenericArgs`. We consume this generic form
//!   directly (verified against the fixtures and `charon rustc` output);
//!   `--monomorphize` is *not* required. Generic parameters lower to
//!   [`Type::Opaque`] placeholders so calls are never wrongly specialized.
//!   Measured trade-off: `--monomorphize` does produce concrete parameter
//!   types, but instantiations render under the same def path (name
//!   collisions) and upstream does not support `dyn Trait` in that mode —
//!   the generic form is the safer default input.
//! * **Reachability.** Only `item_meta.is_local` function declarations are
//!   lowered into [`Program::functions`]; std/external items are skipped so
//!   lowering does not pull in all of `core`/`std`. Calls that resolve to
//!   skipped or unresolvable targets become [`CallTarget::External`] /
//!   [`CallTarget::Dynamic`] wrapped in [`InstrKind::Opaque`], preserving
//!   the call arguments and the callee path.
//! * **Local storage.** MIR locals have no first-class IR counterpart, so
//!   each function gets a synthetic local-frame aggregate value and local
//!   `i` is modeled as `frame.field(i)` projections. This preserves place
//!   structure (including projections through locals) without inventing
//!   SSA values that MIR does not have.
//! * **Unlowerable constructs** become [`InstrKind::Opaque`] operations
//!   whose `operation` string records the LLBC construct and whose effect
//!   set stays `{Unknown, ExternalEffect}` — no finite effect bound is
//!   fabricated.

mod body;
mod dedup;
mod expr;
mod types;

use std::collections::{BTreeMap, HashMap};

use ac_frontend::{FileId, Position, Program, SourceFile, SourceSpan, Type, ValidationError};
use ac_llbc::{Dedup, Llbc, SerializedSpan};

use body::FunctionLowerer;
use dedup::DedupTables;

/// Errors that prevent lowering an LLBC document at all.
#[derive(Debug, thiserror::Error)]
pub enum LoweringError {
    /// The input was not valid JSON or did not match the LLBC schema.
    #[error("invalid LLBC document: {0}")]
    Json(#[from] serde_json::Error),
    /// The lowered program failed IR validation. This indicates a lowering
    /// bug; diagnostics are still available via the outcome on success.
    #[error("lowered program failed validation: {0:?}")]
    Validation(Vec<ValidationError>),
}

/// Kind of a lowering diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagnosticKind {
    /// `Llbc::has_errors` or `ItemMeta::has_errors` was set; the item is
    /// excluded from the program and surfaced here instead.
    ItemHasErrors,
    /// The crate-level `has_errors` flag was set.
    CrateHasErrors,
    /// A function body that cannot be lowered (non-`Structured` body, or a
    /// non-`Transparent` opacity); the function is emitted with an opaque
    /// body so direct calls still resolve.
    UnsupportedBody,
    /// A dedup back-reference (`{"Deduplicated":id}`) had no matching
    /// first-seen entry.
    UnresolvedDedup,
}

/// A non-fatal lowering diagnostic.
#[derive(Debug, Clone)]
pub struct Diagnostic {
    /// The LLBC function declaration id this diagnostic belongs to, if any.
    pub function: Option<u64>,
    /// Rendered function name, when known.
    pub function_name: Option<String>,
    pub kind: DiagnosticKind,
    pub message: String,
}

/// Aggregate lowering statistics.
#[derive(Debug, Clone, Default)]
pub struct LoweringStats {
    /// Function declarations seen in `fun_decls`.
    pub functions_seen: usize,
    /// Non-local (external/std) declarations skipped entirely.
    pub functions_external: usize,
    /// Local declarations with errors, skipped with a diagnostic.
    pub functions_errored: usize,
    /// Functions emitted into the program.
    pub functions_lowered: usize,
    /// Functions whose body is a single opaque instruction.
    pub functions_opaque_body: usize,
    /// MIR statements visited.
    pub statements_seen: usize,
    /// Statements lowered without emitting IR (storage markers, nop, etc.).
    pub statements_elided: usize,
    /// Instructions emitted.
    pub instructions: usize,
    /// Instructions emitted as `InstrKind::Opaque`.
    pub opaque_instructions: usize,
    /// Count of opaque instructions per `operation` string.
    pub opaque_operations: BTreeMap<String, usize>,
    /// Dedup back-references that failed to resolve.
    pub dedup_unresolved: usize,
    /// LLBC files referenced by emitted spans.
    pub files_referenced: usize,
}

/// Result of a successful lowering.
#[derive(Debug)]
pub struct LoweringOutcome {
    pub program: Program,
    pub diagnostics: Vec<Diagnostic>,
    pub stats: LoweringStats,
}

/// A resolved source span plus its macro-origin flag.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SpanInfo {
    pub span: SourceSpan,
    pub macro_origin: bool,
}

/// Lower an [`Llbc`] document.
///
/// The `SerDedup` first-seen tables are rebuilt from the typed document
/// itself (`DedupTables::collect_llbc`); no second raw-JSON parse is
/// needed.
///
/// # Errors
///
/// Returns [`LoweringError::Validation`] when the lowered program fails
/// IR validation (a lowering bug).
pub fn lower(llbc: &Llbc) -> Result<LoweringOutcome, LoweringError> {
    let stage_timing = std::env::var_os("AC_STAGE_TIMING").is_some();
    let t_collect = stage_timing.then(std::time::Instant::now);
    let tables = DedupTables::collect_llbc(llbc);
    if let Some(t) = t_collect {
        eprintln!("ac-stage lower_collect {}", t.elapsed().as_millis());
    }
    let mut cx = Lowering {
        llbc,
        tables: &tables,
        file_ids: HashMap::new(),
        files: Vec::new(),
        fun_ids: HashMap::new(),
        sig_tys: HashMap::new(),
        trait_method_impls: HashMap::new(),
        selected: Vec::new(),
        diagnostics: Vec::new(),
        stats: LoweringStats::default(),
    };
    let t_prepare = stage_timing.then(std::time::Instant::now);
    cx.prepare();
    if let Some(t) = t_prepare {
        eprintln!("ac-stage lower_prepare {}", t.elapsed().as_millis());
    }
    let t_program = stage_timing.then(std::time::Instant::now);
    let program = cx.lower_program()?;
    if let Some(t) = t_program {
        eprintln!("ac-stage lower_program {}", t.elapsed().as_millis());
    }
    Ok(LoweringOutcome {
        program,
        diagnostics: cx.diagnostics,
        stats: cx.stats,
    })
}

/// Convenience: parse an LLBC document from a string and lower it.
///
/// Parsing goes through [`Llbc::from_json_str`], which tolerates
/// nesting deeper than `serde_json`'s default recursion cap — real
/// `.llbc` output exceeds it (issue #202, `abc483_e`).
///
/// # Errors
///
/// Returns [`LoweringError::Json`] when the input is not valid JSON / LLBC,
/// or [`LoweringError::Validation`] when the lowered program fails IR
/// validation (a lowering bug).
pub fn lower_str(input: &str) -> Result<LoweringOutcome, LoweringError> {
    let llbc = Llbc::from_json_str(input)?;
    lower(&llbc)
}

/// A function declaration that implements (or defaults) a trait method,
/// indexed for trait-dispatch resolution.
///
/// `types` holds the raw dedup-shaped `GenericArgs.types` of the impl's
/// `trait_ref` — `[Self, trait args…]` — lowered lazily at match time.
#[derive(Debug, Clone)]
pub(crate) struct TraitMethodImpl {
    /// The `FunDeclId` of the impl/default method.
    pub(crate) fun_id: u64,
    /// `true` for `FunSource::TraitDefault` (the trait's default body),
    /// `false` for `FunSource::TraitImpl`.
    pub(crate) is_default: bool,
    /// Raw `generics.types` JSON of the `trait_ref` (self type first).
    pub(crate) types: Vec<serde_json::Value>,
}

struct Lowering<'a> {
    llbc: &'a Llbc,
    tables: &'a DedupTables<'a>,
    /// Map from LLBC `File::id` (u64) to `ac_frontend::FileId` index.
    file_ids: HashMap<u64, u32>,
    files: Vec<SourceFile>,
    /// Map from LLBC `FunDeclId` to `ac_frontend::FunctionId`.
    fun_ids: HashMap<u64, u32>,
    /// Precomputed return types for every `FunDeclId` (selected or not).
    sig_tys: HashMap<u64, Type>,
    /// `(TraitDeclId, TraitMethodId)` → impl/default method candidates,
    /// used to resolve `FnPtrKind::Trait` call targets.
    trait_method_impls: HashMap<(u64, u64), Vec<TraitMethodImpl>>,
    /// Selected (lowered) `FunDeclId`s in declaration order.
    selected: Vec<u64>,
    diagnostics: Vec<Diagnostic>,
    stats: LoweringStats,
}

impl Lowering<'_> {
    /// Select functions to lower and precompute their signatures.
    fn prepare(&mut self) {
        self.stats.functions_seen = self.llbc.translated.iter_fun_decls().count();
        if self.llbc.has_errors {
            self.diagnostics.push(Diagnostic {
                function: None,
                function_name: None,
                kind: DiagnosticKind::CrateHasErrors,
                message: "LLBC document has_errors flag is set".to_owned(),
            });
        }
        for (def_id, decl) in self.llbc.translated.iter_fun_decls() {
            // Precompute the (possibly generic) return type for *every*
            // declaration — external callees need it too so calls to them
            // keep a meaningful result type.
            let mut misses = 0usize;
            let ret_ty = types::ty_dedup_payload(self.tables, &decl.signature.output).map_or(
                Type::Unit,
                |payload| {
                    types::ty_to_type(self.tables, &self.llbc.translated, payload, &mut misses)
                },
            );
            self.stats.dedup_unresolved += misses;
            self.sig_tys.insert(def_id, ret_ty);

            // Index trait impl/default methods for `FnPtrKind::Trait`
            // call resolution. `src` is raw JSON (`FunSource` embeds
            // impl/trait refs); both `TraitImpl` and `TraitDefault`
            // carry `{trait_ref: {id, generics}, item_id}`.
            if let Some((is_default, trait_id, method_id, types)) = trait_method_src(&decl.src) {
                self.trait_method_impls
                    .entry((trait_id, method_id))
                    .or_default()
                    .push(TraitMethodImpl {
                        fun_id: def_id,
                        is_default,
                        types,
                    });
            }

            let meta = &decl.item_meta;
            if meta.has_errors {
                self.stats.functions_errored += 1;
                self.diagnostics.push(Diagnostic {
                    function: Some(def_id),
                    function_name: Some(types::render_name(&meta.name)),
                    kind: DiagnosticKind::ItemHasErrors,
                    message: "function item has_errors flag is set; excluded".to_owned(),
                });
                continue;
            }
            if !meta.is_local {
                self.stats.functions_external += 1;
                continue;
            }
            self.fun_ids.insert(
                def_id,
                u32::try_from(self.selected.len()).unwrap_or(u32::MAX),
            );
            self.selected.push(def_id);
        }
    }

    fn lower_program(&mut self) -> Result<Program, LoweringError> {
        let mut functions = Vec::with_capacity(self.selected.len());
        let mut entry = None;
        let llbc = self.llbc;
        // `selected` is taken so the loop can mutably borrow `self` for the
        // per-function lowering context.
        let selected = std::mem::take(&mut self.selected);
        for def_id in selected {
            let Some(decl) = llbc.translated.fun_decl(def_id) else {
                continue;
            };
            let index = u32::try_from(functions.len()).unwrap_or(u32::MAX);
            let function = FunctionLowerer::new(self, decl, def_id).lower();
            if function.name == "main" || function.name.ends_with("::main") {
                entry = Some(ac_frontend::FunctionId(index));
            }
            self.stats.functions_lowered += 1;
            functions.push(function);
        }
        let files = std::mem::take(&mut self.files);
        let program = Program {
            schema_version: ac_frontend::PROGRAM_IR_SCHEMA_VERSION.to_owned(),
            entry,
            functions,
            files,
        };
        if let Err(errors) = program.validate() {
            return Err(LoweringError::Validation(errors));
        }
        Ok(program)
    }

    /// Map an LLBC file id to a program `FileId`, registering the file.
    fn file_id(&mut self, llbc_file_id: u64) -> u32 {
        if let Some(&id) = self.file_ids.get(&llbc_file_id) {
            return id;
        }
        let id = u32::try_from(self.files.len()).unwrap_or(u32::MAX);
        let file = self
            .llbc
            .translated
            .files
            .iter()
            .find(|f| f.id == llbc_file_id);
        let name = file.map_or_else(
            || format!("<unknown llbc file {llbc_file_id}>"),
            |f| match &f.name {
                ac_llbc::FileName::Virtual(p)
                | ac_llbc::FileName::Local(p)
                | ac_llbc::FileName::NotReal(p) => p.clone(),
            },
        );
        self.files.push(SourceFile { name });
        self.file_ids.insert(llbc_file_id, id);
        self.stats.files_referenced += 1;
        id
    }

    /// Convert an LLBC span JSON payload (`SerializedSpan` shape) to a
    /// [`SpanInfo`], registering the file.
    fn span_from_json(&mut self, span: &serde_json::Value) -> Option<SpanInfo> {
        let data = span.get("data")?;
        let file_id = data.get("file_id")?.as_u64()?;
        let (line, col) = loc(data.get("beg")?)?;
        let (end_line, end_col) = loc(data.get("end")?)?;
        let macro_origin = span
            .get("generated_from_span")
            .is_some_and(|g| !g.is_null());
        Some(SpanInfo {
            span: SourceSpan {
                file: FileId(self.file_id(file_id)),
                start: Position { line, column: col },
                end: Position {
                    line: end_line,
                    column: end_col,
                },
            },
            macro_origin,
        })
    }

    /// Resolve a `Dedup<SerializedSpan>` (typed) to a [`SpanInfo`].
    fn span_of(&mut self, d: &Dedup<SerializedSpan>) -> Option<SpanInfo> {
        match d {
            Dedup::Value(_, s) | Dedup::Untagged(s) => Some(self.span_typed(s)),
            Dedup::Deduplicated(id) => {
                let payload = self
                    .tables
                    .span
                    .get(id)
                    .or_else(|| {
                        self.stats.dedup_unresolved += 1;
                        None
                    })?
                    .clone();
                self.span_from_json(&payload)
            }
        }
    }

    fn span_typed(&mut self, s: &SerializedSpan) -> SpanInfo {
        // LLBC columns are 0-based; IR columns are 1-based.
        let file = self.file_id(s.data.file_id);
        SpanInfo {
            span: SourceSpan {
                file: FileId(file),
                start: Position {
                    line: u32_sat(s.data.beg.line),
                    column: u32_sat(s.data.beg.col.saturating_add(1)),
                },
                end: Position {
                    line: u32_sat(s.data.end.line),
                    column: u32_sat(s.data.end.col.saturating_add(1)),
                },
            },
            macro_origin: s.generated_from_span.is_some(),
        }
    }
}

/// Extract `(is_default, trait_id, method_id, trait_ref.types)` from a
/// `FunDecl.src` JSON node.
///
/// `FunSource::TraitImpl`/`TraitDefault` serialize as
/// `{"TraitImpl": {"trait_ref": {"id": T, "generics": {"types": […]}},
/// "item_id": M, …}}` / `{"TraitDefault": {…same…}}`; every other source
/// kind returns `None`.
fn trait_method_src(src: &serde_json::Value) -> Option<(bool, u64, u64, Vec<serde_json::Value>)> {
    let serde_json::Value::Object(map) = src else {
        return None;
    };
    if map.len() != 1 {
        return None;
    }
    let (kind, inner) = map.iter().next()?;
    let is_default = match kind.as_str() {
        "TraitImpl" => false,
        "TraitDefault" => true,
        _ => return None,
    };
    let trait_ref = inner.get("trait_ref")?;
    let trait_id = trait_ref.get("id")?.as_u64()?;
    let method_id = inner.get("item_id")?.as_u64()?;
    let types = trait_ref
        .get("generics")
        .and_then(|g| g.get("types"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    Some((is_default, trait_id, method_id, types))
}

/// Saturating `u64` → `u32` for span coordinates (files are far below the
/// limit in practice).
fn u32_sat(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Extract `(line, column)` from an LLBC `Loc` JSON node, converting the
/// 0-based column to the IR's 1-based convention.
fn loc(v: &serde_json::Value) -> Option<(u32, u32)> {
    let line = v.get("line")?.as_u64()?;
    let col = v.get("col")?.as_u64()?;
    Some((u32_sat(line), u32_sat(col.saturating_add(1))))
}
