//! LLBC (Charon) JSON deserialization layer.
//!
//! This crate is the schema boundary between Charon's beta LLBC format and
//! the rest of the `ac` pipeline (issue #196 groundwork, parent #143 RA2,
//! design doc `docs/requirements/static-resource-analysis-design-v0.2.1.md`
//! §5.2, spike evidence `docs/spikes/analysis/188-ra2-charon-entrance.md` §5).
//! Charon is pinned to `charon_version` 0.1.331 produced by
//! `nightly-2026-11-25`; LLBC is a beta format that tracks rustc nightly, so
//! all schema churn is absorbed here and must not leak into consumers.
//!
//! # Scope
//!
//! - Fully typed: the crate root ([`Llbc`]), the [`TranslatedCrate`]
//!   container, the `files` table, [`ItemMeta`]/[`AttrInfo`]/[`Name`],
//!   [`GenericParams`], [`FunDecl`]/[`TypeDecl`] headers, [`FunSig`],
//!   [`Body`], and the structured statement tree ([`ExprBody`], [`Block`],
//!   [`Statement`], [`StatementKind`]).
//! - Dedup-preserving: fields serialized through Charon's `SerDedup`
//!   wrapper ([`Dedup`]) keep their `Value`/`Deduplicated`/`Untagged`
//!   representation so the implicit per-type dedup tables stay intact.
//! - Opaque-but-preserved: deeply nested leaf payloads that the RA2
//!   lowering layer (RA2-1c) has not yet needed typed — places, rvalues,
//!   operands, `Ty`/`TraitRef`/`ConstantExpr` bodies, layouts, trait
//!   declarations — are kept as [`serde_json::Value`] (or the [`Ty`]
//!   newtype) verbatim. Nothing is dropped; unknown shapes degrade to
//!   [`StatementKind::Unknown`] or `extra` maps instead of failing.
//!
//! This crate performs **no** lowering to `ac-frontend`'s Program IR, no
//! filesystem/process/network access, and contains no `unsafe` code.
//!
//! # Unknown-field policy
//!
//! `deny_unknown_fields` is deliberately *not* used: beta schema drift
//! must not break deserialization of real `.llbc` files. Instead:
//!
//! - Record-level structs ([`ItemMeta`], [`AttrInfo`], [`GenericParams`],
//!   [`FunSig`], [`FunDecl`], [`TypeDecl`], [`RuntimeChecks`], [`File`])
//!   capture unrecognized keys into an `extra` map for cheap inspection.
//! - Body-tree structs ([`ExprBody`], [`Block`], [`Statement`], [`Local`],
//!   [`Locals`]) ignore unknown keys (serde default); their `kind` payloads
//!   are already preserved verbatim inside [`StatementKind`].
//! - Statement kinds unknown to this crate version deserialize as
//!   [`StatementKind::Unknown`] with the raw JSON payload intact.
//!
//! # Dedup wire format
//!
//! Charon serializes selected types (`Span`, `Ty`, `TraitRef`,
//! `ConstantExpr`, `SizeExpr`, `InhabitedPredicate`) through
//! `utils::dedup::SerDedup`, producing one of three shapes depending on
//! whether the value is new, repeated, or serialized without dedup state:
//!
//! - `{"Value": [id, <payload>]}` — first occurrence of a value; `id`
//!   indexes the implicit per-Rust-type table in first-seen order.
//! - `{"Deduplicated": id}` — reference to an earlier `Value` entry *of the
//!   same Rust type*.
//! - `{"Untagged": <payload>}` — emitted when the surrounding context is
//!   serialized without dedup state (e.g. inside stateless `ItemMeta`).
//!
//! [`Dedup`] models all three. Because tables are implicit and
//! order-dependent, resolving `Deduplicated` ids requires replaying the
//! file in serialization order per [`Dedup`] instantiation; that resolver
//! is intentionally left to consumers (RA2-1c) until needed.

mod body;
mod dedup;
mod items;
mod meta;
mod span;

pub use body::{Block, ExprBody, KnownStatementKind, Local, Locals, Statement, StatementKind};
pub use dedup::{Dedup, Ty};
pub use items::{
    Body, FunDecl, FunSig, GenericParams, Llbc, RuntimeChecks, TranslatedCrate, TypeDecl,
    value_from_json_str,
};
pub use meta::{AttrInfo, ItemMeta, ItemOpacity, Name};
pub use span::{File, FileName, Loc, SerializedSpan, SpanData};
