//! Evaluation toolsets: the versioned bundle of official AHC tools (generator,
//! tester, visualizer, scorer) and the contest-specific evaluation contract
//! they implement (H-01, spike #11 §8.1).
//!
//! Evaluation semantics are delegated to the official tools themselves; this
//! type records *which* contract applies so trials can be interpreted
//! correctly (batch vs interactive, score direction, absolute vs relative).

use std::collections::BTreeSet;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::ids::{ContestId, EvaluationToolsetId, ProblemId};

pub mod acquire;
pub mod build;
pub mod layout;
pub mod manager;

pub use acquire::{ToolArchiveLink, ToolFetcher, find_tool_archives, task_page_url};
pub use build::{BuildOutcome, build_tools, toolchain_info};
pub use layout::{ArchiveLayout, detect_layout, extract_archive};
pub use manager::{PrepareOptions, PreparedToolset, ToolProbe, ToolsetManager};

/// Errors surfaced while acquiring, building, or probing a toolset.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Tool acquisition and builds are unix-only in Phase 1 (ADR-0006);
    /// Windows/WSL support lands later.
    #[error("unsupported platform: AHC tool builds require a unix environment")]
    UnsupportedPlatform,
    /// Fetching a page or archive failed.
    #[error("fetch failed for {url}: {reason}")]
    Fetch {
        /// URL that could not be fetched.
        url: String,
        /// Transport- or parse-level reason.
        reason: String,
    },
    /// The remote server answered with a non-success status.
    #[error("fetch of {url} returned HTTP {status}")]
    HttpStatus {
        /// URL that was requested.
        url: String,
        /// HTTP status code.
        status: u16,
    },
    /// The downloaded archive does not match the expected SHA-256.
    #[error("archive hash mismatch for {url}: expected {expected}, got {actual}")]
    HashMismatch {
        /// Archive URL.
        url: String,
        /// Expected lowercase hex SHA-256.
        expected: String,
        /// Actual lowercase hex SHA-256.
        actual: String,
    },
    /// The archive could not be read as a zip or exceeded safety limits.
    #[error("invalid tool archive: {0}")]
    InvalidArchive(String),
    /// The extracted tree does not match the official tools layout
    /// (spike #11 §2).
    #[error("unrecognized tool archive layout: {0}")]
    UnrecognizedLayout(String),
    /// No official tool archive link was found on the task page.
    #[error("no tool archive link found on {url}")]
    NoArchiveLink {
        /// Task page URL that was scanned.
        url: String,
    },
    /// Building the official tools failed.
    #[error("tool build failed: {0}")]
    Build(String),
    /// A tool binary failed its health probe.
    #[error("tool probe failed for {tool}: {reason}")]
    Probe {
        /// Tool kind that failed.
        tool: ToolKind,
        /// Failure reason.
        reason: String,
    },
    /// Filesystem failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Invalid contest or problem identity in a toolset configuration.
    #[error("invalid toolset configuration: {0}")]
    InvalidConfig(String),
    /// Persistence failure.
    #[error("store error: {0}")]
    Store(#[from] ac_services::data::Error),
    /// JSON (de)serialization failure.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Which official tools a toolset provides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ToolKind {
    /// Input generator (`gen`).
    Generator,
    /// Batch/interactive tester that drives the solver.
    Tester,
    /// Visualizer / scorer (`vis`).
    Visualizer,
    /// Standalone scorer, when distinct from the visualizer.
    Scorer,
}

impl ToolKind {
    /// Official binary / `src/bin` entry name for this tool
    /// (`gen`, `tester`, `vis`, `score`; spike #11 §2–§3).
    #[must_use]
    pub fn binary_name(self) -> &'static str {
        match self {
            Self::Generator => "gen",
            Self::Tester => "tester",
            Self::Visualizer => "vis",
            Self::Scorer => "score",
        }
    }
}

impl std::fmt::Display for ToolKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.binary_name())
    }
}

/// Execution protocol the contest's tools implement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolProtocol {
    /// Solver reads all input, writes all output (`gen`/`vis` style).
    Batch,
    /// Tester drives the solver turn by turn (reactive style).
    Interactive,
}

/// Whether a higher or lower score is better.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScoreDirection {
    /// Higher score is better.
    Maximize,
    /// Lower score is better.
    Minimize,
}

/// How the official score is expressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScoreKind {
    /// Absolute score; locally comparable across runs.
    Absolute,
    /// Score relative to a reference (e.g. best score). The local record keeps
    /// the raw value only — the official relative figure is never computed
    /// locally (spike #11 §8.4, §9).
    RelativeReference,
}

/// Toolchain that built the official tools, for reproducibility.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainInfo {
    /// `rustc --version` output at build time.
    pub rustc_version: String,
    /// `cargo --version` output at build time.
    pub cargo_version: String,
}

/// A versioned set of official evaluation tools for one problem.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvaluationToolset {
    /// Toolset identifier.
    pub id: EvaluationToolsetId,
    /// Problem this toolset evaluates.
    #[serde(with = "crate::ids::problem_ref_string")]
    pub problem: ProblemId,
    /// Download source the tools were fetched from.
    pub source_url: String,
    /// SHA-256 (lowercase hex) of the fetched archive.
    pub archive_sha256: String,
    /// Execution protocol.
    pub protocol: ToolProtocol,
    /// Score direction for comparisons.
    pub score_direction: ScoreDirection,
    /// Score expression kind.
    pub score_kind: ScoreKind,
    /// Which official tools are present.
    pub tools: BTreeSet<ToolKind>,
    /// Version identifier of the seeds file (e.g. its content hash or tag),
    /// when the contest ships one.
    pub seeds_version: Option<String>,
    /// Toolchain that built the tools, when recorded.
    pub toolchain: Option<ToolchainInfo>,
    /// When this toolset was registered.
    pub created_at: SystemTime,
}

/// Resource limits the product enforces around the official tools.
///
/// Official `gen`/`tester`/`vis` binaries do not measure or enforce
/// time/memory themselves (spike #11 §3, §8.2); these values are recorded
/// per contest so the evaluation layer can apply them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluationLimits {
    /// Wall-clock limit per solver invocation, milliseconds.
    pub time_limit_ms: Option<u64>,
    /// Memory limit per solver invocation, MiB.
    pub memory_limit_mb: Option<u64>,
}

/// Which visualizer surface the toolset records for H-06.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VisualizerSource {
    /// The locally built official `vis` binary.
    LocalTool,
    /// The official web visualizer. Recorded as a fallback source only —
    /// `ac` does not drive the page (spike #11 §9, H-06).
    WebPage {
        /// URL of the official web visualizer for this contest.
        url: String,
    },
}

/// Contest-specific configuration supplied when preparing a toolset.
///
/// Fields the archive itself determines (present tools, protocol) may be
/// overridden here when the contest deviates from the observed template.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContestToolConfig {
    /// Contest the tools belong to (e.g. `ahc074`).
    pub contest: ContestId,
    /// Problem label within the contest (`a`, `b`, …).
    pub problem: String,
    /// Whether a higher or lower score wins; read from the problem
    /// statement, not detectable from the archive.
    pub score_direction: ScoreDirection,
    /// Absolute vs reference-relative score expression.
    pub score_kind: ScoreKind,
    /// Explicit protocol override. `None` detects from the archive:
    /// a `tester` binary implies `Interactive`, otherwise `Batch`
    /// (spike #11 §2).
    pub protocol: Option<ToolProtocol>,
    /// Limits the harness must enforce around solver invocations.
    pub limits: EvaluationLimits,
    /// Version tag for the shipped `seeds.txt`; defaults to the file's
    /// SHA-256 prefix when the archive ships one.
    pub seeds_version: Option<String>,
    /// Visualizer surface, including the web fallback option.
    pub visualizer: VisualizerSource,
}

impl ContestToolConfig {
    /// Problem identifier (`{contest}_{problem}`).
    ///
    /// `problem` is a label (`a`, `b`, …), but callers that surface the
    /// full problem id — the TUI form shows `ahc001_a`-style ids
    /// everywhere — may pass it verbatim; strip a redundant
    /// `{contest}_` prefix so both forms resolve to the same id.
    ///
    /// # Errors
    ///
    /// Returns an error when the configured contest or problem label
    /// cannot form an official problem identity.
    pub fn problem_id(&self) -> Result<ProblemId, ac_services::problem_ref::ProblemRefError> {
        let prefix = format!("{}_", self.contest.as_str());
        let label = self
            .problem
            .strip_prefix(prefix.as_str())
            .unwrap_or(self.problem.as_str());
        ProblemId::new(
            self.contest.as_str(),
            format!("{}_{}", self.contest.as_str(), label),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolset_records_contract_fields() {
        let toolset = EvaluationToolset {
            id: EvaluationToolsetId::new("ts-1"),
            problem: ProblemId::new("ahc001", "ahc001_a").expect("valid problem"),
            source_url: "https://atcoder.jp/contests/ahc001/tasks/ahc001_a".to_owned(),
            archive_sha256: "ab".repeat(32),
            protocol: ToolProtocol::Interactive,
            score_direction: ScoreDirection::Maximize,
            score_kind: ScoreKind::RelativeReference,
            tools: BTreeSet::from([ToolKind::Generator, ToolKind::Tester]),
            seeds_version: Some("seeds-v1".to_owned()),
            toolchain: None,
            created_at: SystemTime::UNIX_EPOCH,
        };
        assert_eq!(toolset.protocol, ToolProtocol::Interactive);
        assert!(toolset.tools.contains(&ToolKind::Tester));
        assert!(!toolset.tools.contains(&ToolKind::Visualizer));
    }

    #[test]
    fn problem_id_accepts_label_or_full_id() {
        let mut config = ContestToolConfig {
            contest: ContestId::new("ahc999"),
            problem: "a".to_owned(),
            score_direction: ScoreDirection::Maximize,
            score_kind: ScoreKind::Absolute,
            protocol: None,
            limits: EvaluationLimits::default(),
            seeds_version: None,
            visualizer: VisualizerSource::LocalTool,
        };
        assert_eq!(config.problem_id().expect("valid").task(), "ahc999_a");
        config.problem = "ahc999_a".to_owned();
        assert_eq!(config.problem_id().expect("valid").task(), "ahc999_a");
        config.problem = "b".to_owned();
        assert_eq!(config.problem_id().expect("valid").task(), "ahc999_b");
    }

    #[test]
    fn problem_id_rejects_path_like_problem_labels() {
        let mut config = ContestToolConfig {
            contest: ContestId::new("ahc999"),
            problem: "../a".to_owned(),
            score_direction: ScoreDirection::Maximize,
            score_kind: ScoreKind::Absolute,
            protocol: None,
            limits: EvaluationLimits::default(),
            seeds_version: None,
            visualizer: VisualizerSource::LocalTool,
        };
        assert!(config.problem_id().is_err());
        config.problem = "ahc999_a".to_owned();
        assert_eq!(config.problem_id().expect("valid").task(), "ahc999_a");
    }
}
