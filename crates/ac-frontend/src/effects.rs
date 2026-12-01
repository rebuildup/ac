//! Side-effect classification for IR instructions (design doc §5.1).
//!
//! Every [`crate::Instr`] carries an [`EffectSet`] describing what the
//! operation may affect beyond its produced value. The categories mirror the
//! design doc's `Read / Write / Parse / Buffer / Iterator / ExternalEffect`
//! list plus [`Effect::Unknown`], which marks effects the producer could not
//! classify — in practice only [`crate::InstrKind::Opaque`] instructions may
//! carry it (enforced by [`crate::Program::validate`]).
//!
//! The set is *may*-analysis style: an instruction lists every effect it can
//! have on any execution. Absence of an effect is a claim by the producer;
//! the analyzer may rely on it only for instructions whose semantics it
//! trusts (library contracts, verified lowering).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// One side-effect category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Consumes external input or reads mutable external state (stdin bytes,
    /// file reads, `static mut`, environment).
    Read,
    /// Produces externally visible output or mutates external state (stdout
    /// writes, file writes, externally visible `static` mutation).
    Write,
    /// Parses/decodes raw input into typed values (e.g. `str::parse`,
    /// scanner tokenization). Parse can fail; failure surfaces as a panic
    /// effect or a diverging branch per the instruction's semantics.
    Parse,
    /// Buffering behavior internal to reader/writer adapters
    /// (`BufReader`/`BufWriter` fill and flush). Tracked separately from
    /// `Read`/`Write` because buffer residency is a memory-cost concern.
    Buffer,
    /// Iterator-protocol steps: `next` calls, adapter state transitions,
    /// lazy consumption. Iterator effects are what make `map`/`filter`/
    /// `collect` cost analysis possible without expanding loops.
    Iterator,
    /// An effect outside the analyzed program that the IR cannot see into:
    /// FFI, OS services, or library internals without a pinned contract.
    ExternalEffect,
    /// At least one side effect the producer could not classify.
    ///
    /// Only [`crate::InstrKind::Opaque`] may carry this variant; see
    /// [`crate::OpaqueOp`] for the cost/termination contract that accompanies
    /// unknown effects.
    Unknown,
}

/// A set of [`Effect`]s an instruction may have.
///
/// Serializes as a JSON array of effect names. Empty means "pure with respect
/// to the classified effect space" — a claim only as strong as the producer's
/// contracts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EffectSet(BTreeSet<Effect>);

impl EffectSet {
    /// An empty effect set (pure instruction).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An effect set containing exactly `effects`.
    #[must_use]
    pub fn of(effects: impl IntoIterator<Item = Effect>) -> Self {
        Self(effects.into_iter().collect())
    }

    /// Adds an effect, returning whether it was newly inserted.
    pub fn insert(&mut self, effect: Effect) -> bool {
        self.0.insert(effect)
    }

    /// Whether the set contains `effect`.
    #[must_use]
    pub fn contains(&self, effect: Effect) -> bool {
        self.0.contains(&effect)
    }

    /// Whether the set is empty (no classified effects).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether the set contains [`Effect::Unknown`].
    #[must_use]
    pub fn has_unknown(&self) -> bool {
        self.contains(Effect::Unknown)
    }

    /// Iterates over the effects in canonical (declaration) order.
    pub fn iter(&self) -> impl Iterator<Item = Effect> + '_ {
        self.0.iter().copied()
    }

    /// The number of distinct effects.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl FromIterator<Effect> for EffectSet {
    fn from_iter<I: IntoIterator<Item = Effect>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}
