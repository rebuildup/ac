//! Item metadata: names, spans, attributes, and per-item flags.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::dedup::Dedup;
use crate::span::SerializedSpan;

/// A user-visible item name: the path of [`PathElem`]s from crate root to
/// the item (upstream `Name` is a transparent `Vec<PathElem>`).
///
/// Path elements are kept as raw JSON: they are externally-tagged enums
/// (`Ident`, `Builtin`, `Impl`, `Instantiated`, `Target`) whose payload
/// shapes reach into generics and target info we do not model yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Name(pub Vec<serde_json::Value>);

/// Attribute and visibility information attached to an item, field or
/// variant.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AttrInfo {
    /// `#[...]` attributes. Kept raw: the attribute enum distinguishes
    /// builtin and custom attributes with deep payloads.
    #[serde(default)]
    pub attributes: Vec<serde_json::Value>,
    /// Inline hints (functions only).
    #[serde(default)]
    pub inline: Option<serde_json::Value>,
    /// Name override from `charon::rename` / `charon::variants_prefix`, if
    /// any.
    #[serde(default)]
    pub rename: Option<String>,
    /// Whether the item is declared `pub`.
    #[serde(default)]
    pub public: bool,
    /// Whether the item is reachable/nameable from outside its crate.
    #[serde(default)]
    pub exported: bool,
    /// Keys this crate version does not model (beta schema drift).
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// How much of an item Charon translated.
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ItemOpacity {
    /// The item was translated fully.
    #[default]
    Transparent,
    /// Translation depends on the normal Rust visibility of the contents.
    Foreign,
    /// Only the name and signature were translated; contents were not.
    Opaque,
    /// Nothing of the item was translated.
    Invisible,
    /// An opacity level added by a newer Charon version.
    #[serde(other)]
    Unknown,
}

/// Meta information shared by functions, type decls, globals, trait decls
/// and trait impls.
///
/// Upstream `ItemMeta` is `#[serde_state(stateless)]`, so its fields are
/// inlined without dedup wrappers; notably `span` appears as
/// [`Dedup::Untagged`] here even though the same [`SerializedSpan`] type
/// uses `Value`/`Deduplicated` inside function bodies.
///
/// The flag fields mirror upstream `ItemMeta` one-to-one; they are schema
/// data, not independent booleans, so the excessive-bools lint does not
/// apply.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemMeta {
    /// The item's path name.
    pub name: Name,
    /// The source span of the item.
    pub span: Dedup<SerializedSpan>,
    /// The source text of the item, if recorded.
    #[serde(default)]
    pub source_text: Option<String>,
    /// Attributes and visibility.
    #[serde(default)]
    pub attr_info: AttrInfo,
    /// `true` if the item belongs to the local crate, `false` if it comes
    /// from an external crate (e.g. std/core/alloc).
    #[serde(default)]
    pub is_local: bool,
    /// Whether the item was selected as a translation starting point.
    #[serde(default)]
    pub started_from: bool,
    /// Whether the item is declared in an `extern { .. }` block.
    #[serde(default)]
    pub is_extern: bool,
    /// How much of the item was translated.
    #[serde(default)]
    pub opacity: ItemOpacity,
    /// The rustc lang item this corresponds to, if any.
    #[serde(default)]
    pub lang_item: Option<serde_json::Value>,
    /// The rustc diagnostic item identifier, if any.
    #[serde(default)]
    pub diagnostic_item: Option<String>,
    /// Whether an error occurred while translating this item. Callers must
    /// surface this; it is never silently ignored.
    #[serde(default)]
    pub has_errors: bool,
    /// Keys this crate version does not model (beta schema drift).
    #[serde(flatten, default)]
    pub extra: BTreeMap<String, serde_json::Value>,
}
