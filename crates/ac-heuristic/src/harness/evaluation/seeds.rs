//! Seed-set management (H-02, issue #30): define, persist, and recall
//! train/eval seed collections for an evaluation toolset.
//!
//! [`SeedSetManager::define`] resolves a [`SeedSpec`] into entries and
//! upserts a `seed_sets` row whose id derives from the toolset, kind, and
//! resolved content — re-defining the same collection is idempotent.
//! The persisted `spec` keeps the generation parameters so a set stays
//! reproducible even though only the resolved entries feed `gen`.

use std::time::SystemTime;

use ac_services::files::fingerprint_bytes;
use ac_services::repos::SeedSetRecord;
use ac_services::store::Store;
use serde_json::json;

use crate::evaluation::Error;
use crate::ids::{EvaluationToolsetId, SeedSetId};
use crate::seed_set::{SeedEntry, SeedKind, SeedOrigin, SeedSet, SeedSpec};

/// Creates and reads persisted [`SeedSet`]s.
///
/// Like [`crate::toolset::ToolsetManager`], the manager borrows the
/// [`Store`] and is used from the store-owning thread.
pub struct SeedSetManager<'a> {
    store: &'a Store,
}

impl<'a> SeedSetManager<'a> {
    /// Creates a manager over `store`.
    #[must_use]
    pub fn new(store: &'a Store) -> Self {
        Self { store }
    }

    /// Resolves `spec` and persists the resulting seed set for `toolset`
    /// under `kind` (`train`/`eval`).
    ///
    /// The id is content-derived (`{toolset}-{kind}-{sha[..12]}` over the
    /// resolved entries), so defining the same collection twice upserts
    /// the same row.
    ///
    /// # Errors
    ///
    /// Returns [`Error::SeedSpec`] when the spec cannot be resolved and
    /// [`Error::Store`] on persistence failure.
    pub fn define(
        &self,
        toolset: &EvaluationToolsetId,
        kind: SeedKind,
        spec: &SeedSpec,
    ) -> Result<SeedSet, Error> {
        let entries = spec.resolve()?;
        let set = SeedSet {
            id: seed_set_id(toolset, kind, &entries),
            toolset: toolset.clone(),
            kind,
            entries,
            origin: match spec {
                SeedSpec::File(path) => SeedOrigin::SeedsFile { path: path.clone() },
                _ => SeedOrigin::Explicit,
            },
            created_at: SystemTime::now(),
        };
        self.store
            .seed_sets()
            .upsert(&record_from_seed_set(&set, Some(spec)))?;
        Ok(set)
    }

    /// Fetches a persisted seed set.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] on query failure and
    /// [`Error::CorruptRecord`] when stored JSON does not map back.
    pub fn get(&self, id: &SeedSetId) -> Result<Option<SeedSet>, Error> {
        self.store
            .seed_sets()
            .get(id.as_str())?
            .map(|record| seed_set_from_record(&record))
            .transpose()
    }

    /// Lists persisted seed sets for `toolset`, optionally filtered by
    /// `kind` (`None` lists both train and eval sets).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Store`] on query failure and
    /// [`Error::CorruptRecord`] when stored JSON does not map back.
    pub fn list(
        &self,
        toolset: &EvaluationToolsetId,
        kind: Option<SeedKind>,
    ) -> Result<Vec<SeedSet>, Error> {
        self.store
            .seed_sets()
            .list_by_toolset(toolset.as_str(), kind.map(SeedKind::as_str))?
            .iter()
            .map(seed_set_from_record)
            .collect()
    }
}

/// Content-derived id: identical entries under the same toolset+kind
/// always resolve to the same seed set.
fn seed_set_id(toolset: &EvaluationToolsetId, kind: SeedKind, entries: &[SeedEntry]) -> SeedSetId {
    let canonical = json!({
        "toolset": toolset.as_str(),
        "kind": kind.as_str(),
        "entries": entries,
    });
    let fingerprint = fingerprint_bytes(canonical.to_string().as_bytes());
    SeedSetId::new(format!(
        "{}-{}-{}",
        toolset.as_str(),
        kind.as_str(),
        &fingerprint.sha256[..12]
    ))
}

/// Maps a domain [`SeedSet`] to its persistence DTO.
pub(crate) fn record_from_seed_set(set: &SeedSet, spec: Option<&SeedSpec>) -> SeedSetRecord {
    SeedSetRecord {
        id: set.id.as_str().to_owned(),
        toolset: set.toolset.as_str().to_owned(),
        kind: set.kind.as_str().to_owned(),
        entries: serde_json::to_value(&set.entries).unwrap_or(serde_json::Value::Null),
        origin: serde_json::to_value(&set.origin).ok(),
        spec: spec.and_then(|spec| serde_json::to_value(spec).ok()),
        created_at: 0,
        updated_at: 0,
    }
}

/// Maps a persisted [`SeedSetRecord`] back to the domain type.
pub(crate) fn seed_set_from_record(record: &SeedSetRecord) -> Result<SeedSet, Error> {
    let entries: Vec<SeedEntry> = serde_json::from_value(record.entries.clone())
        .map_err(|err| Error::CorruptRecord(format!("seed_sets.{} entries: {err}", record.id)))?;
    let kind = SeedKind::parse(&record.kind).ok_or_else(|| {
        Error::CorruptRecord(format!("seed_sets.{} kind {:?}", record.id, record.kind))
    })?;
    let origin: SeedOrigin = record
        .origin
        .clone()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|err| Error::CorruptRecord(format!("seed_sets.{} origin: {err}", record.id)))?
        .unwrap_or(SeedOrigin::Explicit);
    Ok(SeedSet {
        id: SeedSetId::new(record.id.clone()),
        toolset: EvaluationToolsetId::new(record.toolset.clone()),
        kind,
        entries,
        origin,
        created_at: SystemTime::UNIX_EPOCH,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_services::store::Store;

    fn store() -> Store {
        let mut store = Store::open_in_memory().expect("store");
        store.migrate().expect("migrate");
        store
    }

    #[test]
    fn define_persists_and_lists_by_kind() {
        let store = store();
        let manager = SeedSetManager::new(&store);
        let toolset = EvaluationToolsetId::new("ts-1");

        let eval = manager
            .define(
                &toolset,
                SeedKind::Eval,
                &SeedSpec::Range {
                    start: 0,
                    end: 4,
                    step: 2,
                },
            )
            .expect("define eval");
        assert_eq!(eval.kind, SeedKind::Eval);
        assert_eq!(eval.len(), 3);

        let train = manager
            .define(&toolset, SeedKind::Train, &SeedSpec::Values(vec![99]))
            .expect("define train");
        assert_ne!(eval.id, train.id);

        // Same spec re-defined → same content-derived id, upserted row.
        let again = manager
            .define(
                &toolset,
                SeedKind::Eval,
                &SeedSpec::Range {
                    start: 0,
                    end: 4,
                    step: 2,
                },
            )
            .expect("redefine");
        assert_eq!(again.id, eval.id);

        let evals = manager.list(&toolset, Some(SeedKind::Eval)).expect("list");
        assert_eq!(evals.len(), 1);
        assert_eq!(evals[0].entries.len(), 3);
        let all = manager.list(&toolset, None).expect("list all");
        assert_eq!(all.len(), 2);
        assert_eq!(
            manager.get(&eval.id).expect("get").expect("present").kind,
            SeedKind::Eval
        );
    }
}
