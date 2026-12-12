//! Candidate selection (promote) and submit-source resolution
//! (H-08, issue #32).
//!
//! [`promote`] pins one manifest candidate as the experiment's
//! selection: the choice persists on `experiments.promoted_candidate`
//! (schema v7) and every change is appended to the `events` log, so
//! switching back to a past candidate is the same first-class
//! operation — there is no separate "unpin" state to get stuck in.
//!
//! [`submit_source`] resolves the promoted (or explicitly named)
//! candidate's [`SourcePin`] and re-fingerprints the pinned path. The
//! submission pipeline then fixes *those exact bytes*; the fingerprint
//! check here is what guarantees submitted bytes == evaluated bytes —
//! a drifted `Reference` snapshot fails with [`Error::SourceDrift`]
//! instead of silently submitting different code.
//!
//! [`holdout_seed_sets`] lists `SeedKind::Eval` seed sets of the
//! experiment's toolset that the experiment did *not* select on — the
//! honest-measurement holdout for final candidate checks. Running them
//! goes through [`evaluation_plans`], which rebuilds
//! [`EvaluationPlan`]s from the manifest pins (solver program from the
//! build pin, falling back to the source path for script solvers).

use std::path::PathBuf;

use ac_services::files;
use ac_services::store::Store;
use serde_json::json;

use crate::candidate::Candidate;
use crate::evaluation::{Error, EvaluationPlan, SolverBinding};
use crate::experiment::manager::{CandidateInput, ExperimentManager, ExperimentRequest};
use crate::experiment::manifest::{CandidatePin, ExperimentManifest, SourcePin};
use crate::ids::{CandidateId, ExperimentId, ProblemId, SeedSetId};
use crate::seed_set::SeedKind;

/// Outcome of [`promote`].
#[derive(Debug, serde::Serialize)]
pub struct Promotion {
    /// Experiment whose selection changed.
    pub experiment: ExperimentId,
    /// Newly promoted candidate.
    pub candidate: CandidateId,
    /// Previously promoted candidate, when any — the switch-back record.
    pub previous: Option<CandidateId>,
    /// Manifest pin of the promoted candidate (source fingerprint the
    /// submit path will verify against).
    pub pin: CandidatePin,
}

/// Current selection of an experiment.
#[derive(Debug, serde::Serialize)]
pub struct Selection {
    /// Experiment inspected.
    pub experiment: ExperimentId,
    /// Promoted candidate id, when one is pinned.
    pub candidate: Option<CandidateId>,
    /// Manifest pin of the promoted candidate, when resolvable.
    pub pin: Option<CandidatePin>,
}

/// A verified submit source: the pinned path plus the fingerprint the
/// pipeline must reproduce byte-for-byte.
#[derive(Debug, serde::Serialize)]
pub struct SubmitSource {
    /// Candidate being submitted.
    pub candidate: CandidateId,
    /// Path the submission bytes are read from (snapshot copy or
    /// verified workspace file).
    pub path: PathBuf,
    /// Fingerprint recorded in the manifest — the equality contract.
    pub sha256: String,
    /// Pinned byte length.
    pub byte_length: u64,
    /// Fingerprint measured just now; equals `sha256` on success.
    pub verified_sha256: String,
    /// Build identity of the solver that was evaluated, when the
    /// candidate has a build pin — links the submitted source to the
    /// evaluated binary in the provenance chain.
    pub build_id: Option<crate::ids::BuildId>,
}

/// Pins `candidate` as the experiment's promoted selection.
///
/// Re-promoting any earlier candidate is the supported way to switch
/// back; the previous selection is returned and logged.
///
/// # Errors
///
/// Returns [`Error::ExperimentNotFound`],
/// [`Error::CorruptRecord`] for undecodable manifests,
/// [`Error::UnknownCandidate`] when the candidate is not pinned by the
/// manifest, and [`Error::Store`]/[`Error::Json`] otherwise.
pub fn promote(
    store: &Store,
    experiment: &ExperimentId,
    candidate: &CandidateId,
) -> Result<Promotion, Error> {
    let manager = ExperimentManager::new(store);
    let manifest = manager.manifest(experiment)?;
    let pin = manifest
        .candidates
        .iter()
        .find(|pin| &pin.id == candidate)
        .cloned()
        .ok_or_else(|| Error::UnknownCandidate {
            experiment: experiment.clone(),
            candidate: candidate.clone(),
        })?;
    let previous = store
        .experiments()
        .get(experiment.as_str())?
        .ok_or_else(|| Error::ExperimentNotFound(experiment.clone()))?
        .promoted_candidate
        .map(CandidateId::new);
    store
        .experiments()
        .set_promoted(experiment.as_str(), Some(candidate.as_str()))?;
    let _ = store.events().append(
        "experiment.promoted",
        json!({
            "experiment": experiment.as_str(),
            "candidate": candidate.as_str(),
            "previous": previous.as_ref().map(CandidateId::as_str),
        }),
    );
    Ok(Promotion {
        experiment: experiment.clone(),
        candidate: candidate.clone(),
        previous,
        pin,
    })
}

/// Reads the experiment's current selection without changing it.
///
/// # Errors
///
/// Same lookup errors as [`promote`].
pub fn selection(store: &Store, experiment: &ExperimentId) -> Result<Selection, Error> {
    let manager = ExperimentManager::new(store);
    let record = store
        .experiments()
        .get(experiment.as_str())?
        .ok_or_else(|| Error::ExperimentNotFound(experiment.clone()))?;
    let manifest = manager.manifest(experiment)?;
    let candidate = record.promoted_candidate.map(CandidateId::new);
    let pin = candidate.as_ref().and_then(|id| {
        manifest
            .candidates
            .iter()
            .find(|pin| &pin.id == id)
            .cloned()
    });
    Ok(Selection {
        experiment: experiment.clone(),
        candidate,
        pin,
    })
}

/// The default baseline for comparisons: the promoted candidate when
/// it is still pinned by the manifest, else the first manifest
/// candidate (registration order).
///
/// # Errors
///
/// Same lookup errors as [`selection`], plus
/// [`Error::CorruptRecord`] when the manifest pins no candidates.
pub fn default_baseline(store: &Store, experiment: &ExperimentId) -> Result<CandidateId, Error> {
    let current = selection(store, experiment)?;
    if let Some(candidate) = current.candidate {
        if current.pin.is_some() {
            return Ok(candidate);
        }
    }
    let manager = ExperimentManager::new(store);
    let manifest = manager.manifest(experiment)?;
    manifest
        .candidates
        .first()
        .map(|pin| pin.id.clone())
        .ok_or_else(|| Error::CorruptRecord(format!("experiment {experiment} pins no candidates")))
}

/// Resolves the submit source for `experiment`: the explicitly named
/// candidate, or the promoted one when `candidate` is `None`.
///
/// The pinned path is re-fingerprinted and must still match the
/// manifest's `sha256`/`byte_length`; a mismatch means the evaluated
/// bytes are gone and the submission is refused rather than diverging.
///
/// # Errors
///
/// Returns [`Error::NotPromoted`] when no candidate is named and none
/// is promoted, [`Error::UnknownCandidate`] for unpinned candidates,
/// [`Error::SourceDrift`] on fingerprint mismatch, and
/// [`Error::Io`]/[`Error::Store`] on filesystem/persistence failure.
pub fn submit_source(
    store: &Store,
    experiment: &ExperimentId,
    candidate: Option<&CandidateId>,
) -> Result<SubmitSource, Error> {
    let manager = ExperimentManager::new(store);
    let manifest = manager.manifest(experiment)?;
    let candidate = match candidate {
        Some(id) => id.clone(),
        None => store
            .experiments()
            .get(experiment.as_str())?
            .ok_or_else(|| Error::ExperimentNotFound(experiment.clone()))?
            .promoted_candidate
            .map(CandidateId::new)
            .ok_or_else(|| Error::NotPromoted(experiment.clone()))?,
    };
    let pin = manifest
        .candidates
        .iter()
        .find(|pin| pin.id == candidate)
        .ok_or_else(|| Error::UnknownCandidate {
            experiment: experiment.clone(),
            candidate: candidate.clone(),
        })?;
    let mut source = verified_source(&candidate, &pin.source)?;
    source.build_id = pin.build.as_ref().map(|build| build.build_id.clone());
    Ok(source)
}

/// Fingerprint-checks one [`SourcePin`] and returns the verified
/// submit source.
fn verified_source(candidate: &CandidateId, pin: &SourcePin) -> Result<SubmitSource, Error> {
    let fingerprint = files::fingerprint_file(&pin.path)?;
    if fingerprint.sha256 != pin.sha256 || fingerprint.byte_length != pin.byte_length {
        return Err(Error::SourceDrift {
            candidate: candidate.clone(),
            expected_sha256: pin.sha256.clone(),
            actual_sha256: fingerprint.sha256,
        });
    }
    Ok(SubmitSource {
        candidate: candidate.clone(),
        path: pin.path.clone(),
        sha256: pin.sha256.clone(),
        byte_length: pin.byte_length,
        verified_sha256: fingerprint.sha256,
        build_id: None,
    })
}

/// Eval-kind seed sets of the experiment's toolset that the experiment
/// did *not* select on — the holdout pool for honest final measurement.
///
/// # Errors
///
/// Returns [`Error::ExperimentNotFound`], [`Error::CorruptRecord`],
/// and [`Error::Store`] on lookup failures.
pub fn holdout_seed_sets(
    store: &Store,
    experiment: &ExperimentId,
) -> Result<Vec<SeedSetId>, Error> {
    let manager = ExperimentManager::new(store);
    let manifest = manager.manifest(experiment)?;
    let used: std::collections::BTreeSet<String> = manifest
        .seed_sets
        .iter()
        .map(|pin| pin.id.as_str().to_owned())
        .collect();
    Ok(store
        .seed_sets()
        .list_by_toolset(manifest.toolset.id.as_str(), Some(SeedKind::Eval.as_str()))?
        .iter()
        .filter(|record| !used.contains(record.id.as_str()))
        .map(|record| SeedSetId::new(record.id.clone()))
        .collect())
}

/// Rebuilds [`CandidateInput`]s from a manifest so a derived
/// (e.g. holdout) experiment can be defined with identical sources,
/// parameters, and build pins.
#[must_use]
pub fn candidate_inputs(manifest: &ExperimentManifest) -> Vec<CandidateInput> {
    manifest
        .candidates
        .iter()
        .map(|pin| CandidateInput {
            candidate: Candidate {
                id: pin.id.clone(),
                problem: pin.problem.clone(),
                source_path: pin.source.workspace_path.clone(),
                source_sha256: pin.source.sha256.clone(),
                git_commit: pin.git_commit.clone(),
                parameters: pin.parameters.clone(),
                created_at: std::time::SystemTime::now(),
            },
            build: pin
                .build
                .as_ref()
                .map(|build| crate::experiment::build::SolverBuild {
                    program: build.program.clone(),
                    toolchain: build.toolchain.clone(),
                    profile: build.profile.clone(),
                    flags: build.flags.clone(),
                    mode: build.mode,
                    built_at: build.built_at,
                })
                .map(crate::experiment::manager::SolverBuildInput::Provided),
            snapshot: pin.source.mode,
        })
        .collect()
}

/// Defines the holdout experiment for `experiment` when it does not
/// exist yet: same problem/toolset/candidates, restricted to
/// [`holdout_seed_sets`]. Returns the holdout experiment id and the
/// seed sets it covers (empty when no holdout sets exist).
///
/// # Errors
///
/// Same as [`ExperimentManager::define`] plus the holdout lookup
/// errors.
pub fn ensure_holdout_experiment(
    store: &Store,
    experiment: &ExperimentId,
) -> Result<(ExperimentId, Vec<SeedSetId>), Error> {
    let manager = ExperimentManager::new(store);
    let seed_sets = holdout_seed_sets(store, experiment)?;
    if seed_sets.is_empty() {
        return Ok((holdout_id(experiment), Vec::new()));
    }
    let holdout = holdout_id(experiment);
    if store.experiments().get(holdout.as_str())?.is_none() {
        let record = store
            .experiments()
            .get(experiment.as_str())?
            .ok_or_else(|| Error::ExperimentNotFound(experiment.clone()))?;
        let manifest = manager.manifest(experiment)?;
        manager.define(&ExperimentRequest {
            id: holdout.clone(),
            session_id: record.session_id.clone(),
            problem: manifest.candidates.first().map_or_else(
                || {
                    ProblemId::from_task_slug(record.problem.clone()).map_err(|err| {
                        Error::CorruptRecord(format!("experiments.{} problem: {err}", record.id))
                    })
                },
                |pin| Ok(pin.problem.clone()),
            )?,
            toolset: manifest.toolset.id.clone(),
            seed_sets: seed_sets.clone(),
            candidates: candidate_inputs(&manifest),
            policy: Some(manifest.policy.clone()),
        })?;
    }
    Ok((holdout, seed_sets))
}

/// Deterministic holdout experiment id derived from the source
/// experiment.
#[must_use]
pub fn holdout_id(experiment: &ExperimentId) -> ExperimentId {
    ExperimentId::new(format!("{}-holdout", experiment.as_str()))
}

/// Builds one [`EvaluationPlan`] per seed set of `experiment`'s
/// manifest, with solver programs taken from the build pins (the
/// source path is the fallback for script solvers).
///
/// `experiment_id` may differ from `experiment` — used to run the
/// holdout experiment under its own id.
///
/// # Errors
///
/// Returns [`Error::ExperimentNotFound`], [`Error::CorruptRecord`],
/// and [`Error::Store`] on lookup failures.
pub fn evaluation_plans(
    store: &Store,
    experiment: &ExperimentId,
    experiment_id: &ExperimentId,
) -> Result<Vec<EvaluationPlan>, Error> {
    let manager = ExperimentManager::new(store);
    let manifest = manager.manifest(experiment)?;
    let record = store
        .experiments()
        .get(experiment.as_str())?
        .ok_or_else(|| Error::ExperimentNotFound(experiment.clone()))?;
    let problem = manifest.candidates.first().map_or_else(
        || {
            ProblemId::from_task_slug(record.problem.clone()).map_err(|err| {
                Error::CorruptRecord(format!("experiments.{} problem: {err}", record.id))
            })
        },
        |pin| Ok(pin.problem.clone()),
    )?;
    let candidates: Vec<SolverBinding> = manifest.candidates.iter().map(solver_binding).collect();
    Ok(manifest
        .seed_sets
        .iter()
        .map(|pin| EvaluationPlan {
            id: experiment_id.clone(),
            session_id: record.session_id.clone(),
            problem: problem.clone(),
            toolset: manifest.toolset.id.clone(),
            seed_set: pin.id.clone(),
            candidates: candidates.clone(),
        })
        .collect())
}

/// Builds [`EvaluationPlan`]s for the holdout experiment covering
/// `seed_sets` (typically from [`holdout_seed_sets`]).
///
/// # Errors
///
/// Same as [`evaluation_plans`].
pub fn holdout_plans(
    store: &Store,
    experiment: &ExperimentId,
    seed_sets: &[SeedSetId],
) -> Result<Vec<EvaluationPlan>, Error> {
    let manager = ExperimentManager::new(store);
    let manifest = manager.manifest(experiment)?;
    let record = store
        .experiments()
        .get(experiment.as_str())?
        .ok_or_else(|| Error::ExperimentNotFound(experiment.clone()))?;
    let problem = manifest.candidates.first().map_or_else(
        || {
            ProblemId::from_task_slug(record.problem.clone()).map_err(|err| {
                Error::CorruptRecord(format!("experiments.{} problem: {err}", record.id))
            })
        },
        |pin| Ok(pin.problem.clone()),
    )?;
    let candidates: Vec<SolverBinding> = manifest.candidates.iter().map(solver_binding).collect();
    let holdout = holdout_id(experiment);
    Ok(seed_sets
        .iter()
        .map(|id| EvaluationPlan {
            id: holdout.clone(),
            session_id: record.session_id.clone(),
            problem: problem.clone(),
            toolset: manifest.toolset.id.clone(),
            seed_set: id.clone(),
            candidates: candidates.clone(),
        })
        .collect())
}

/// Maps a manifest candidate pin to a runner [`SolverBinding`]: the
/// pinned build program when present, else the pinned source path
/// (script solvers are executable sources).
fn solver_binding(pin: &CandidatePin) -> SolverBinding {
    SolverBinding {
        candidate: pin.id.clone(),
        program: pin
            .build
            .as_ref()
            .map_or_else(|| pin.source.path.clone(), |build| build.program.clone()),
        args: Vec::new(),
        build: pin.build.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluation::SeedSetManager;
    use crate::experiment::manager::ExperimentManager;
    use crate::experiment::snapshot::SnapshotMode;
    use crate::ids::{EvaluationToolsetId, ProblemId};
    use crate::seed_set::SeedSpec;
    use ac_services::repos::ToolsetRecord;
    use std::collections::BTreeMap;
    use std::time::SystemTime;

    fn migrated_store() -> Store {
        let mut store = Store::open_in_memory().expect("store");
        store.migrate().expect("migrate");
        store
    }

    fn insert_toolset(store: &Store) {
        store
            .toolsets()
            .insert(&ToolsetRecord {
                id: "ts-1".to_owned(),
                contest: "ahc001".to_owned(),
                problem: "ahc001_a".to_owned(),
                protocol: "batch".to_owned(),
                score_direction: "max".to_owned(),
                score_kind: "absolute".to_owned(),
                tools: serde_json::json!(["Generator", "Scorer"]),
                source_url: "https://example.test/tools.zip".to_owned(),
                archive_sha256: "ab".repeat(32),
                seeds_version: None,
                toolchain: None,
                status: "ready".to_owned(),
                failure: None,
                failure_detail: None,
                install_root: Some("/tmp/toolset".to_owned()),
                config: Some(serde_json::json!({
                    "contest": "ahc001",
                    "problem": "a",
                    "score_direction": "Maximize",
                    "score_kind": "Absolute",
                    "limits": {"time_limit_ms": 2000, "memory_limit_mb": 1024},
                    "visualizer": {"LocalTool": null}
                })),
                fetched_at: None,
                created_at: 0,
                updated_at: 0,
            })
            .expect("toolset");
    }

    fn define_seeds(store: &Store, kind: SeedKind, seeds: &[u64]) -> SeedSetId {
        SeedSetManager::new(store)
            .define(
                &EvaluationToolsetId::new("ts-1"),
                kind,
                &SeedSpec::Values(seeds.to_vec()),
            )
            .expect("seeds")
            .id
    }

    fn candidate(dir: &std::path::Path, name: &str, body: &str) -> Candidate {
        let path = dir.join(name);
        std::fs::write(&path, body).expect("write source");
        Candidate {
            id: CandidateId::new(name.trim_end_matches(".rs")),
            problem: ProblemId::new("ahc001", "ahc001_a").expect("valid problem"),
            source_path: path,
            source_sha256: String::new(),
            git_commit: None,
            parameters: BTreeMap::new(),
            created_at: SystemTime::UNIX_EPOCH,
        }
    }

    fn define_experiment(
        store: &Store,
        dir: &std::path::Path,
        id: &str,
        seed_sets: Vec<SeedSetId>,
    ) -> ExperimentId {
        let experiment = ExperimentId::new(id);
        ExperimentManager::new(store)
            .define(&ExperimentRequest {
                id: experiment.clone(),
                session_id: None,
                problem: ProblemId::new("ahc001", "ahc001_a").expect("valid problem"),
                toolset: EvaluationToolsetId::new("ts-1"),
                seed_sets,
                candidates: vec![
                    CandidateInput {
                        candidate: candidate(dir, "a.rs", "fn a() {}"),
                        build: None,
                        snapshot: SnapshotMode::Reference,
                    },
                    CandidateInput {
                        candidate: candidate(dir, "b.rs", "fn b() {}"),
                        build: None,
                        snapshot: SnapshotMode::Reference,
                    },
                ],
                policy: None,
            })
            .expect("define");
        experiment
    }

    #[test]
    fn promote_roundtrip_and_switch_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = migrated_store();
        insert_toolset(&store);
        let seeds = define_seeds(&store, SeedKind::Train, &[1, 2]);
        let experiment = define_experiment(&store, dir.path(), "exp-1", vec![seeds]);

        assert_eq!(selection(&store, &experiment).expect("sel").candidate, None);

        let first = promote(&store, &experiment, &CandidateId::new("a")).expect("promote a");
        assert_eq!(first.previous, None);
        assert_eq!(first.pin.id, CandidateId::new("a"));

        let second = promote(&store, &experiment, &CandidateId::new("b")).expect("promote b");
        assert_eq!(second.previous, Some(CandidateId::new("a")));

        // Switching back to the earlier candidate is the same op.
        let back = promote(&store, &experiment, &CandidateId::new("a")).expect("switch back");
        assert_eq!(back.previous, Some(CandidateId::new("b")));
        assert_eq!(
            selection(&store, &experiment).expect("sel").candidate,
            Some(CandidateId::new("a"))
        );
    }

    #[test]
    fn promote_rejects_unknown_candidate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = migrated_store();
        insert_toolset(&store);
        let seeds = define_seeds(&store, SeedKind::Train, &[1]);
        let experiment = define_experiment(&store, dir.path(), "exp-2", vec![seeds]);
        let err = promote(&store, &experiment, &CandidateId::new("zzz")).expect_err("must fail");
        assert!(matches!(err, Error::UnknownCandidate { .. }));
    }

    #[test]
    fn submit_source_verifies_pinned_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = migrated_store();
        insert_toolset(&store);
        let seeds = define_seeds(&store, SeedKind::Train, &[1]);
        let experiment = define_experiment(&store, dir.path(), "exp-3", vec![seeds]);
        promote(&store, &experiment, &CandidateId::new("a")).expect("promote");

        let source = submit_source(&store, &experiment, None).expect("source");
        assert_eq!(source.candidate, CandidateId::new("a"));
        assert_eq!(source.sha256, source.verified_sha256);
        assert_eq!(source.path, dir.path().join("a.rs"));

        // Drift the file: the submit source must refuse.
        std::fs::write(dir.path().join("a.rs"), "fn a() { /* changed */ }").expect("rewrite");
        let err = submit_source(&store, &experiment, None).expect_err("drift");
        assert!(matches!(err, Error::SourceDrift { .. }));
    }

    #[test]
    fn submit_source_requires_promotion_or_explicit_candidate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = migrated_store();
        insert_toolset(&store);
        let seeds = define_seeds(&store, SeedKind::Train, &[1]);
        let experiment = define_experiment(&store, dir.path(), "exp-4", vec![seeds]);

        let err = submit_source(&store, &experiment, None).expect_err("no promotion");
        assert!(matches!(err, Error::NotPromoted(_)));
        // Explicit candidate bypasses promotion.
        let source =
            submit_source(&store, &experiment, Some(&CandidateId::new("b"))).expect("explicit");
        assert_eq!(source.candidate, CandidateId::new("b"));
    }

    #[test]
    fn holdout_lists_only_unused_eval_sets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = migrated_store();
        insert_toolset(&store);
        let train = define_seeds(&store, SeedKind::Train, &[1, 2]);
        let eval_used = define_seeds(&store, SeedKind::Eval, &[10, 11]);
        let eval_unused = define_seeds(&store, SeedKind::Eval, &[20, 21]);
        let experiment = define_experiment(&store, dir.path(), "exp-5", vec![train, eval_used]);

        let holdout = holdout_seed_sets(&store, &experiment).expect("holdout");
        assert_eq!(holdout, vec![eval_unused.clone()]);

        // The holdout experiment reuses the same candidates on the
        // unused eval set only.
        let (holdout_id, sets) =
            ensure_holdout_experiment(&store, &experiment).expect("ensure holdout");
        assert_eq!(holdout_id.as_str(), "exp-5-holdout");
        assert_eq!(sets, vec![eval_unused.clone()]);
        let manifest = ExperimentManager::new(&store)
            .manifest(&holdout_id)
            .expect("holdout manifest");
        assert_eq!(manifest.seed_sets.len(), 1);
        assert_eq!(manifest.seed_sets[0].id, eval_unused);
        assert_eq!(manifest.candidates.len(), 2);
    }
}
