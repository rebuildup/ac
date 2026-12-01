//! The `SerDedup` wire wrapper Charon applies to selected types.
//!
//! See the crate-level docs for the format description. [`Dedup`] mirrors
//! `charon::utils::dedup::SerDedup`:
//!
//! - `Value(id, payload)` — `{"Value": [id, payload]}`, first occurrence.
//! - `Deduplicated(id)` — `{"Deduplicated": id}`, back-reference.
//! - `Untagged(payload)` — `{"Untagged": payload}`, no dedup state.
//!
//! Dedup ids are allocated per serialized Rust type in first-seen order;
//! the same numeric id in two different [`Dedup`] instantiations refers to
//! unrelated values. [`Ty`] exists so that `Dedup<Ty>` keeps the `Ty`
//! namespace distinct from e.g. `Dedup<SerializedSpan>` for a future
//! resolver.

use serde::{Deserialize, Serialize};

/// A value that may appear inline, deduplicated, or untagged, mirroring
/// Charon's `SerDedup<T>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Dedup<T> {
    /// First occurrence of the value: `{"Value": [id, value]}`.
    ///
    /// `id` is the position of this value in the implicit per-type dedup
    /// table; later [`Dedup::Deduplicated`] entries with the same id refer
    /// back to it.
    Value(u64, T),
    /// A reference to an earlier [`Dedup::Value`] entry:
    /// `{"Deduplicated": id}`.
    Deduplicated(u64),
    /// A value serialized without dedup state:
    /// `{"Untagged": value}`. Seen inside stateless contexts such as
    /// [`crate::ItemMeta`].
    Untagged(T),
}

impl<T> Dedup<T> {
    /// The dedup table id carried by `Value`/`Deduplicated` variants.
    pub fn id(&self) -> Option<u64> {
        match self {
            Dedup::Value(id, _) | Dedup::Deduplicated(id) => Some(*id),
            Dedup::Untagged(_) => None,
        }
    }

    /// The inline payload, if this entry carries one (`Value`/`Untagged`).
    pub fn payload(&self) -> Option<&T> {
        match self {
            Dedup::Value(_, payload) | Dedup::Untagged(payload) => Some(payload),
            Dedup::Deduplicated(_) => None,
        }
    }

    /// Whether this entry is a back-reference rather than an inline value.
    pub fn is_deduplicated(&self) -> bool {
        matches!(self, Dedup::Deduplicated(_))
    }
}

/// Opaque serialized form of an LLBC `Ty` (upstream `HashConsed<TyKind>`).
///
/// `Ty` is one of the types Charon routes through `SerDedup`, so it appears
/// as [`Dedup<Ty>`] at use sites. Its payload is a deeply nested type
/// expression (ADT references, arrays, references, ...) whose full schema
/// is intentionally not modeled yet; the JSON is preserved verbatim so RA2
/// lowering can interpret it without re-parsing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Ty(pub serde_json::Value);
