//! Top-level LLBC document and translated-crate items.
//!
//! Wire shape (Charon 0.1.331):
//!
//! ```json
//! {
//!   "charon_version": "0.1.331",
//!   "translated": { "crate_name": ..., "fun_decls": [...], ... },
//!   "has_errors": false
//! }
//! ```
//!
//! `type_decls`, `fun_decls`, `global_decls`, `trait_decls` and
//! `trait_impls` are Charon `IndexMap`s serialized as sparse arrays:
//! position `i` corresponds to declaration id `i`, absent slots are `null`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::body::ExprBody;
use crate::dedup::{Dedup, Ty};
use crate::meta::ItemMeta;
use crate::span::File;

/// Deserializes `T` from a `serde_json` deserializer whose recursion limit
/// is lifted, with the call stack grown on demand by `serde_stacker`.
///
/// `serde_json` caps nesting at 128 levels and fails with `recursion limit
/// exceeded` beyond that. Real `.llbc` documents exceed the cap — Charon
/// preserves deeply nested expression/type payloads verbatim (as
/// [`serde_json::Value`] fields like `src`, `extra`, `global_decls`), and
/// the RA2-5 corpus evaluation hit depth 138 on `abc483_e` (issue #202).
///
/// Trade-off: the depth guard is removed, so pathological input can nest
/// arbitrarily deep. That is bounded in practice twice over — the `.llbc`
/// byte size is capped upstream by the extraction output budget (32 MiB
/// default, `ac-llbc-extract`), and `serde_stacker` grows heap-backed stack
/// segments per nesting level instead of overflowing the native stack, so
/// memory stays proportional to the actual nesting rather than crashing.
/// Recursive `Drop`/`Debug`/`PartialEq` on the resulting `Value` tree is
/// *not* stacker-protected; depths in the thousands remain safe on the
/// default stack, which is far beyond what Charon emits for real sources.
fn deserialize_unbounded<'de, T, R>(
    mut de: serde_json::Deserializer<R>,
) -> Result<T, serde_json::Error>
where
    T: Deserialize<'de>,
    R: serde_json::de::Read<'de>,
{
    de.disable_recursion_limit();
    T::deserialize(serde_stacker::Deserializer::new(&mut de))
}

/// Parses the raw [`serde_json::Value`] view of an `.llbc` JSON document
/// with the same relaxed recursion handling as [`Llbc::from_json_str`].
///
/// `ac-llbc-lowering` needs the untyped document to replay Charon's
/// `SerDedup` first-seen tables; parsing it through plain
/// `serde_json::from_str` would re-impose the 128-level limit that
/// [`Llbc::from_json_str`] just lifted.
///
/// # Errors
///
/// Returns the [`serde_json::Error`] produced by malformed JSON.
pub fn value_from_json_str(input: &str) -> Result<serde_json::Value, serde_json::Error> {
    deserialize_unbounded(serde_json::Deserializer::from_str(input))
}

/// The root of an `.llbc` JSON document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Llbc {
    /// The Charon version that produced this file (e.g. `"0.1.331"`).
    /// This is the generator identity; consumers should record it and
    /// expect breakage across Charon upgrades — the beta schema tracks
    /// rustc nightly.
    pub charon_version: String,
    /// The translated crate contents.
    pub translated: TranslatedCrate,
    /// Whether Charon encountered errors translating the crate. When
    /// `true` the crate description is partial; consumers must surface
    /// this and must not treat missing items as absent-from-source.
    #[serde(default)]
    pub has_errors: bool,
    /// Keys this crate version does not model (beta schema drift).
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Llbc {
    /// Parse an `.llbc` document from a JSON string.
    ///
    /// Parsing goes through [`deserialize_unbounded`]: real Charon output
    /// can nest deeper than `serde_json`'s default recursion limit of 128
    /// (deeply nested expressions/types preserved verbatim in `extra`,
    /// `src`, or `serde_json::Value` payloads — observed at depth 138 in
    /// the RA2-5 corpus evaluation, issue #202).
    ///
    /// # Errors
    ///
    /// Returns the [`serde_json::Error`] produced by malformed JSON or a
    /// document that does not match the LLBC schema.
    pub fn from_json_str(input: &str) -> Result<Self, serde_json::Error> {
        deserialize_unbounded(serde_json::Deserializer::from_str(input))
    }

    /// Parse an `.llbc` document from JSON bytes.
    ///
    /// # Errors
    ///
    /// Returns the [`serde_json::Error`] produced by malformed JSON or a
    /// document that does not match the LLBC schema.
    pub fn from_json_slice(input: &[u8]) -> Result<Self, serde_json::Error> {
        deserialize_unbounded(serde_json::Deserializer::from_slice(input))
    }

    /// Whether any translated item reports `item_meta.has_errors`.
    ///
    /// The top-level [`Llbc::has_errors`] flag only says Charon saw errors
    /// somewhere; this aggregates the per-item flags across all decl
    /// tables so callers can locate them.
    #[must_use]
    pub fn any_item_has_errors(&self) -> bool {
        self.translated
            .type_decls
            .iter()
            .flatten()
            .any(|decl| decl.item_meta.has_errors)
            || self
                .translated
                .fun_decls
                .iter()
                .flatten()
                .any(|decl| decl.item_meta.has_errors)
    }
}

/// Runtime check configuration recorded in the crate.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuntimeChecks {
    /// Whether undefined-behavior checks were enabled.
    #[serde(default)]
    pub ub_checks: bool,
    /// Whether arithmetic overflow checks were enabled.
    #[serde(default)]
    pub overflow_checks: bool,
    /// Whether `#[contract]`-style checks were enabled.
    #[serde(default)]
    pub contract_checks: bool,
    /// Keys this crate version does not model (beta schema drift).
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Generic parameters and predicates of a declaration.
///
/// Upstream `GenericParams` holds index-vector tables of region/type/const
/// params plus trait clauses, outlives predicates and trait-associated-type
/// constraints. The element types reach into the type-level schema
/// (`Ty`, `TraitRef`, binders) that is not modeled yet, so the tables are
/// preserved as raw JSON arrays in upstream order.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GenericParams {
    /// Region parameters (`for<'a>` lifetimes).
    #[serde(default)]
    pub regions: Vec<serde_json::Value>,
    /// Type parameters.
    #[serde(default)]
    pub types: Vec<serde_json::Value>,
    /// Const generic parameters.
    #[serde(default)]
    pub const_generics: Vec<serde_json::Value>,
    /// Trait bounds / where-clauses on the parameters.
    #[serde(default)]
    pub trait_clauses: Vec<serde_json::Value>,
    /// Outlives predicates between regions.
    #[serde(default)]
    pub outlives: Vec<serde_json::Value>,
    /// Constraints over trait associated types.
    #[serde(default)]
    pub trait_type_constraints: Vec<serde_json::Value>,
    /// Keys this crate version does not model (beta schema drift).
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// The `translated` section: everything Charon extracted from the crate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranslatedCrate {
    /// The name of the translated crate.
    pub crate_name: String,
    /// The Charon preset used, if any.
    #[serde(default)]
    pub preset: Option<serde_json::Value>,
    /// Per-target information (keyed by target triple). Kept raw: target
    /// descriptors embed cfgs, pointer sizes and primitive alignments.
    pub target_information: serde_json::Value,
    /// Runtime checks enabled for this crate.
    pub runtime_checks: RuntimeChecks,
    /// The source files of the crate and its dependencies. Every
    /// [`crate::SerializedSpan`] `file_id` indexes into this table.
    pub files: Vec<File>,
    /// Names of all registered items, including ones that failed to
    /// translate. Kept raw (`ItemId -> Name` map serialized as
    /// `[{key, value}]` pairs).
    pub item_names: serde_json::Value,
    /// Names of registered associated items.
    pub assoc_item_names: serde_json::Value,
    /// Short (last-element-unique) names of items.
    pub short_names: serde_json::Value,
    /// Type declarations (structs, enums, unions, aliases, opaque types),
    /// sparse: index = `TypeDeclId`, `null` = absent.
    pub type_decls: Vec<Option<TypeDecl>>,
    /// Function declarations, sparse: index = `FunDeclId`, `null` = absent
    /// (e.g. extern declarations without a translated body slot).
    pub fun_decls: Vec<Option<FunDecl>>,
    /// Global (const/static/thread-local) declarations, sparse.
    ///
    /// Kept raw: global decls embed `ConstantExpr` values and sizes that
    /// are not modeled yet.
    pub global_decls: Vec<Option<serde_json::Value>>,
    /// Trait declarations, sparse. Kept raw for the same reason.
    pub trait_decls: Vec<Option<serde_json::Value>>,
    /// Trait implementations, sparse. Kept raw for the same reason.
    pub trait_impls: Vec<Option<serde_json::Value>>,
    /// All reachable items in stable dependency order, when Charon
    /// computed it (`None` with `--no-reorder-decls`).
    pub ordered_decls: Option<serde_json::Value>,
    /// Keys this crate version does not model (beta schema drift).
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl TranslatedCrate {
    /// Look up a function declaration by `FunDeclId` (its index in
    /// [`Self::fun_decls`]).
    #[must_use]
    pub fn fun_decl(&self, def_id: u64) -> Option<&FunDecl> {
        self.fun_decls.get(usize::try_from(def_id).ok()?)?.as_ref()
    }

    /// Look up a type declaration by `TypeDeclId`.
    #[must_use]
    pub fn type_decl(&self, def_id: u64) -> Option<&TypeDecl> {
        self.type_decls.get(usize::try_from(def_id).ok()?)?.as_ref()
    }

    /// Iterate `(FunDeclId, &FunDecl)` over all present function decls.
    pub fn iter_fun_decls(&self) -> impl Iterator<Item = (u64, &FunDecl)> {
        self.fun_decls
            .iter()
            .enumerate()
            .filter_map(|(i, decl)| decl.as_ref().map(|decl| (i as u64, decl)))
    }

    /// Iterate `(TypeDeclId, &TypeDecl)` over all present type decls.
    pub fn iter_type_decls(&self) -> impl Iterator<Item = (u64, &TypeDecl)> {
        self.type_decls
            .iter()
            .enumerate()
            .filter_map(|(i, decl)| decl.as_ref().map(|decl| (i as u64, decl)))
    }
}

/// A function declaration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunDecl {
    /// The `FunDeclId` of this function (equals its index in
    /// [`TranslatedCrate::fun_decls`]).
    pub def_id: u64,
    /// Meta information: name, span, source text, attributes, flags.
    pub item_meta: ItemMeta,
    /// Generic parameters and predicates.
    #[serde(default)]
    pub generics: GenericParams,
    /// The function signature (inputs/output types, ABI, safety).
    pub signature: FunSig,
    /// Where the function came from (`Normal`, `InherentImpl`,
    /// `TraitDefault`, `TraitImpl`, `VTableShim`, `GlobalInitializer`,
    /// `TargetDependent`, ...). Kept raw: variants embed impl/trait refs.
    #[serde(default)]
    pub src: serde_json::Value,
    /// The function body.
    pub body: Body,
    /// Keys this crate version does not model (beta schema drift).
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// A function signature.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunSig {
    /// Whether the function is `unsafe`.
    #[serde(default)]
    pub is_unsafe: bool,
    /// The calling convention (`Rust`, `C`, or a named ABI). Kept raw:
    /// upstream `Abi::Other` carries an arbitrary string.
    #[serde(default)]
    pub abi: serde_json::Value,
    /// Whether this is a C-variadic function.
    #[serde(default)]
    pub is_variadic: bool,
    /// Input parameter types, in order.
    pub inputs: Vec<Dedup<Ty>>,
    /// The return type.
    pub output: Dedup<Ty>,
    /// Keys this crate version does not model (beta schema drift).
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// A type declaration (struct, enum, union, alias, or opaque type).
///
/// Only the header is typed; `src`, `kind`, `layout`,
/// `monomorphic_layouts`, `ptr_metadata` and `marker_traits` are preserved
/// verbatim in [`Self::extra`] until the type-level schema is modeled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypeDecl {
    /// The `TypeDeclId` of this type (equals its index in
    /// [`TranslatedCrate::type_decls`]).
    pub def_id: u64,
    /// Meta information: name, span, attributes, flags.
    pub item_meta: ItemMeta,
    /// Generic parameters and predicates.
    #[serde(default)]
    pub generics: GenericParams,
    /// Remaining upstream fields (`src`, `kind`, `layout`,
    /// `monomorphic_layouts`, `ptr_metadata`, `marker_traits`, ...) kept
    /// verbatim for forward compatibility.
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// The body of a function.
///
/// `Structured` is the default LLBC form; `Unstructured` appears with
/// `--ullbc` (out of scope here and preserved raw); the remaining variants
/// cover extern declarations, intrinsics, deliberately opaque items,
/// missing bodies (incomplete sysroots) and translation errors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Body {
    /// Structured control flow: [`ExprBody`] with nested blocks. Boxed:
    /// bodies are much larger than the other variants.
    Structured(Box<ExprBody>),
    /// Unstructured (U)LLBC body — a MIR-like CFG. Out of scope for this
    /// crate; preserved raw.
    Unstructured(serde_json::Value),
    /// Per-target dispatch façade created by multi-target merging.
    TargetDispatch(serde_json::Value),
    /// Function declared in an `extern { ... }` block.
    Extern {
        /// The foreign symbol name.
        symbol: String,
        /// What the linker binds this symbol to.
        #[serde(default)]
        definition: serde_json::Value,
    },
    /// A Rust intrinsic with an optional fallback body.
    Intrinsic {
        /// The intrinsic name.
        name: String,
        /// Argument names, `None` where unavailable.
        #[serde(default)]
        arg_names: Vec<Option<String>>,
        /// Fallback body function, if any.
        #[serde(default)]
        fallback: Option<serde_json::Value>,
        /// Whether the fallback spec-exactly describes the intrinsic.
        #[serde(default)]
        fallback_is_spec: bool,
    },
    /// The user/Charon config chose not to translate this body.
    Opaque,
    /// The body was not available (e.g. sysroot without MIR).
    Missing,
    /// Charon hit an error translating this body.
    Error(serde_json::Value),
}
