//! The experiment reproducibility manifest (H-04, issue #31).
//!
//! [`ExperimentManifest`] is the versioned JSON payload stored in
//! `experiments.detail` (schema v6). It pins *everything needed to
//! reproduce or audit* an experiment run:
//!
//! - the evaluation toolset (archive hash, protocol, score contract,
//!   toolchain captured at tool-build time — spike #11 §8.1),
//! - the seed sets (content hash of resolved entries plus the persisted
//!   `SeedSetId`, so `gen` inputs regenerate identically),
//! - every candidate's source snapshot (fingerprint + snapshot mode),
//!   parameters, git commit when known, and solver build identity,
//! - the environment description (OS/arch/toolchain) the run was
//!   defined under,
//! - the evaluation limits and the experiment policy in effect.
//!
//! "Reproducible" here means: given the manifest plus the referenced
//! files, the same inputs, solver bytes, and official tools produce the
//! same trials. The manifest deliberately records *pointers and
//! fingerprints*, never file contents (C-11, ADR-0005).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::experiment::build::SolverBuildPin;
use crate::experiment::policy::ExperimentPolicy;
use crate::experiment::snapshot::SnapshotMode;
use crate::ids::{CandidateId, EvaluationToolsetId, ProblemId, SeedSetId};
use crate::seed_set::SeedKind;
use crate::toolset::{EvaluationLimits, ScoreDirection, ScoreKind, ToolProtocol, ToolchainInfo};

/// Manifest schema version; bump when the payload shape changes.
pub const MANIFEST_FORMAT: u32 = 1;

/// Pinned evaluation toolset contract.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolsetPin {
    /// Toolset identifier.
    pub id: EvaluationToolsetId,
    /// SHA-256 of the fetched official archive.
    pub archive_sha256: String,
    /// Batch vs interactive protocol.
    pub protocol: ToolProtocol,
    /// Score direction for comparisons.
    pub score_direction: ScoreDirection,
    /// Absolute vs reference-relative score expression.
    pub score_kind: ScoreKind,
    /// Seeds-file version tag, when the contest ships one.
    pub seeds_version: Option<String>,
    /// Toolchain that built the official tools, when recorded.
    pub toolchain: Option<ToolchainInfo>,
    /// Persisted toolset status at definition time (must be `ready`).
    pub status: String,
}

/// Pinned seed set: identity plus a content fingerprint of the resolved
/// entries so silent drift is detectable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SeedSetPin {
    /// Persisted seed set identifier.
    pub id: SeedSetId,
    /// Train/eval kind.
    pub kind: SeedKind,
    /// Number of resolved seed entries.
    pub seed_count: usize,
    /// SHA-256 over the canonical `{line, seed}` entries.
    pub entries_sha256: String,
}

/// Pinned candidate source snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourcePin {
    /// Effective path evaluation reads (snapshot copy or workspace file).
    pub path: PathBuf,
    /// Original workspace path the snapshot was taken from.
    pub workspace_path: PathBuf,
    /// Snapshot mode applied.
    pub mode: SnapshotMode,
    /// Lowercase hex SHA-256 of the snapshotted bytes.
    pub sha256: String,
    /// Byte length of the snapshotted bytes.
    pub byte_length: u64,
    /// `file_refs` kind the effective path is registered under.
    pub file_ref_kind: String,
}

/// Pinned candidate: source snapshot, parameters, and optional solver
/// build identity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CandidatePin {
    /// Candidate identifier.
    pub id: CandidateId,
    /// Problem the candidate solves.
    #[serde(with = "crate::ids::problem_ref_string")]
    pub problem: ProblemId,
    /// Source snapshot pin.
    pub source: SourcePin,
    /// Named tunable parameters (same map as [`crate::candidate::Candidate`]).
    pub parameters: BTreeMap<String, String>,
    /// Git commit the snapshot relates to, when known.
    pub git_commit: Option<String>,
    /// Solver build identity, when the caller supplied build metadata.
    pub build: Option<SolverBuildPin>,
}

/// Environment description captured at definition time. Values are
/// best-effort provenance, not a guarantee of identical toolchains.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvInfo {
    /// `std::env::consts::OS`.
    pub os: String,
    /// `std::env::consts::ARCH`.
    pub arch: String,
    /// `rustc --version` of the ambient toolchain, when detectable.
    pub rustc_version: Option<String>,
    /// `cargo --version` of the ambient toolchain, when detectable.
    pub cargo_version: Option<String>,
}

impl EnvInfo {
    /// Captures the current platform and, on unix, the ambient Rust
    /// toolchain versions (best-effort; failures yield `None`).
    #[must_use]
    pub fn current() -> Self {
        let toolchain = crate::toolset::build::toolchain_info().ok();
        Self {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            rustc_version: toolchain.as_ref().map(|t| t.rustc_version.clone()),
            cargo_version: toolchain.as_ref().map(|t| t.cargo_version.clone()),
        }
    }
}

/// The reproducibility record of one experiment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExperimentManifest {
    /// Schema version ([`MANIFEST_FORMAT`]).
    pub format: u32,
    /// Pinned evaluation toolset.
    pub toolset: ToolsetPin,
    /// Pinned seed sets, in evaluation order.
    pub seed_sets: Vec<SeedSetPin>,
    /// Pinned candidates, in registration order.
    pub candidates: Vec<CandidatePin>,
    /// Environment the experiment was defined under.
    #[serde(rename = "environment")]
    pub env: EnvInfo,
    /// Evaluation limits in force (from the contest tool config).
    pub limits: EvaluationLimits,
    /// Retention / re-evaluation / protection policy in effect.
    pub policy: ExperimentPolicy,
}

/// Outcome of [`crate::experiment::manager::ExperimentManager::verify`]
/// for a single pinned artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinStatus {
    /// File exists and its fingerprint matches the pin.
    Verified,
    /// File exists but content drifted from the pin.
    Drifted,
    /// File is missing.
    Missing,
}

/// One verified pin inside a [`VerifyReport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinReport {
    /// Candidate the pin belongs to.
    pub candidate: CandidateId,
    /// What was checked (`source`, `solver-binary`, …).
    pub pin: String,
    /// Verification outcome.
    pub status: PinStatus,
}

/// Result of re-checking an experiment's pins against the filesystem.
#[derive(Clone, Debug)]
pub struct VerifyReport {
    /// Experiment verified.
    pub experiment: crate::ids::ExperimentId,
    /// Per-pin outcomes.
    pub pins: Vec<PinReport>,
}

impl VerifyReport {
    /// Returns `true` when every pin verified.
    #[must_use]
    pub fn is_reproducible(&self) -> bool {
        self.pins
            .iter()
            .all(|pin| pin.status == PinStatus::Verified)
    }
}

/// Provenance chain of one experiment (issue #76): for every manifest
/// candidate, the pinned source fingerprint, the pinned solver build
/// identity, the distinct build ids its trials actually recorded, the
/// promotion state, and the linked submission records. This is the
/// read model behind `heuristic manifest`'s provenance block — the
/// source → build → trial → promote → submission trace in one view.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProvenanceReport {
    /// Experiment inspected.
    pub experiment: crate::ids::ExperimentId,
    /// Currently promoted candidate, when any.
    pub promoted: Option<crate::ids::CandidateId>,
    /// Per-candidate chain entries, in manifest order.
    pub candidates: Vec<ProvenanceCandidate>,
    /// Submission records linked to the experiment.
    pub submissions: Vec<ProvenanceSubmission>,
}

/// One candidate's slice of the provenance chain.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProvenanceCandidate {
    /// Candidate identifier.
    pub candidate: crate::ids::CandidateId,
    /// Pinned source SHA-256.
    pub source_sha256: String,
    /// Pinned solver build id, when the candidate has a build pin.
    pub build_id: Option<crate::ids::BuildId>,
    /// Pinned solver binary SHA-256, when a build pin exists.
    pub program_sha256: Option<String>,
    /// Whether this candidate is the promoted selection.
    pub promoted: bool,
    /// Number of persisted trials for this candidate.
    pub trials: usize,
    /// Distinct `solver_build_id` values recorded on those trials'
    /// `detail` — expected to be a subset of `{build_id}`.
    pub trial_build_ids: Vec<String>,
}

/// One submission's slice of the provenance chain.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProvenanceSubmission {
    /// Submission record id.
    pub id: String,
    /// Candidate the submission was built from, when recorded.
    pub candidate: Option<String>,
    /// Submission state-machine position.
    pub state: String,
    /// SHA-256 of the exact bytes sent or intended.
    pub source_sha256: String,
}
